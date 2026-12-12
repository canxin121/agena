use std::collections::{BTreeMap, HashMap};

use agena_provider::{CompletionUsage, OpenAiOutputContent};
use agena_runtime_provider::StreamAccumulatorBudget;
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    CompletionFinishReason, CompletionStreamEvent, ModelId, OpenAiOutputItem,
    OpenAiResponsesResponse, OpenAiTransport, OpenAiUsage, ProviderError, ProviderId,
    finish_reason_with_refusal, malformed_response, metadata_with_annotations,
    responses_model_tool_name, responses_output_call_id, responses_provider_native_tool_event,
    responses_provider_native_tool_stream_key, responses_reasoning_item, utils,
};

pub(super) fn new_stream_budget() -> StreamAccumulatorBudget {
    StreamAccumulatorBudget::new(64 * 1024 * 1024, 1_048_576)
}

pub(super) fn charge_stream(
    provider_id: &str,
    budget: &mut StreamAccumulatorBudget,
    bytes: usize,
) -> Result<(), ProviderError> {
    budget
        .charge(bytes, 1)
        .map_err(|error| utils::json_stream_error(provider_id, error))
}

pub(super) fn charge_json(
    provider_id: &str,
    budget: &mut StreamAccumulatorBudget,
    value: &Value,
) -> Result<(), ProviderError> {
    #[derive(Default)]
    struct ByteCounter(usize);

    impl std::io::Write for ByteCounter {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self.0.saturating_add(bytes.len());
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut bytes = ByteCounter::default();
    serde_json::to_writer(&mut bytes, value)?;
    charge_stream(provider_id, budget, bytes.0)
}

#[derive(Debug, Deserialize)]
pub(super) struct ResponsesStreamEvent {
    #[serde(rename = "type")]
    kind: Option<String>,
    response: Option<OpenAiResponsesResponse>,
    output_index: Option<usize>,
    content_index: Option<usize>,
    summary_index: Option<usize>,
    annotation_index: Option<usize>,
    item_id: Option<String>,
    item: Option<OpenAiOutputItem>,
    part: Option<OpenAiOutputContent>,
    delta: Option<String>,
    text: Option<String>,
    output_text: Option<String>,
    refusal: Option<String>,
    annotation: Option<Value>,
    arguments: Option<String>,
    name: Option<String>,
    namespace: Option<String>,
    call_id: Option<String>,
    usage: Option<OpenAiUsage>,
    id: Option<String>,
    model: Option<String>,
    stop_reason: Option<String>,
    status: Option<Value>,
    error: Option<Value>,
    code: Option<Value>,
    param: Option<String>,
    message: Option<String>,
    should_retry: Option<Value>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TerminalStatus {
    Completed,
    Incomplete,
}

#[derive(Clone, Copy)]
enum OutputItemSource {
    Added,
    Done,
    Terminal { response_complete: bool },
}

impl ResponsesStreamEvent {
    fn check_error(&self, provider_id: &str) -> Result<(), ProviderError> {
        let nested_error = self
            .response
            .as_ref()
            .and_then(|response| response.error.as_ref());
        let status = self.status.as_ref().and_then(Value::as_str);
        let nested_status = self
            .response
            .as_ref()
            .and_then(|response| response.status.as_deref());
        let failed = matches!(
            self.kind.as_deref(),
            Some("response.failed" | "response.cancelled")
        ) || [status, nested_status]
            .into_iter()
            .any(|status| matches!(status, Some("failed" | "cancelled")));
        if (failed
            || self.kind.as_deref() == Some("error")
            || self.error.is_some()
            || nested_error.is_some())
            && let Some(error) = utils::responses_stream_error(
                provider_id,
                &json!({
                    "type": if failed { Some("response.failed") } else { self.kind.as_deref() },
                    "error": self.error,
                    "response": { "error": nested_error },
                    "code": self.code,
                    "param": self.param,
                    "message": self.message,
                    "status": self.status,
                    "should_retry": self.should_retry,
                }),
            )?
        {
            return Err(error);
        }
        Ok(())
    }

    fn terminal_status(&self, provider_id: &str) -> Result<Option<TerminalStatus>, ProviderError> {
        let status = self
            .response
            .as_ref()
            .and_then(|response| response.status.as_deref())
            .or_else(|| self.status.as_ref().and_then(Value::as_str));
        let terminal = match (self.kind.as_deref(), status) {
            (Some("response.completed"), None | Some("completed"))
            | (Some("response.done"), Some("completed")) => TerminalStatus::Completed,
            (Some("response.incomplete"), None | Some("incomplete"))
            | (Some("response.done"), Some("incomplete")) => TerminalStatus::Incomplete,
            (Some("response.completed" | "response.incomplete" | "response.done"), _) => {
                return Err(malformed_response(
                    provider_id,
                    "invalid status in Responses terminal event",
                ));
            }
            _ => return Ok(None),
        };
        Ok(Some(terminal))
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum TextKind {
    Output,
    Refusal,
    Reasoning,
    Summary,
}

impl TextKind {
    fn is_reasoning(self) -> bool {
        matches!(self, Self::Reasoning | Self::Summary)
    }
}

#[derive(Default)]
struct FunctionState {
    call_id: Option<String>,
    name: Option<String>,
    namespace: Option<String>,
    arguments: String,
    final_arguments_seen: bool,
    item_arguments_seen: bool,
    ready: Option<bool>,
}

impl FunctionState {
    fn update_identity(
        &mut self,
        call_id: Option<String>,
        name: Option<String>,
        namespace: Option<String>,
    ) {
        self.call_id = utils::normalize_optional_text(call_id).or(self.call_id.take());
        self.name = utils::normalize_optional_text(name).or(self.name.take());
        self.namespace = utils::normalize_optional_text(namespace).or(self.namespace.take());
    }
}

struct HostedState {
    stream_key: String,
    payload: Option<Value>,
    terminal: bool,
}

#[derive(Default)]
struct OutputState {
    output_index: Option<usize>,
    has_wire_identity: bool,
    in_terminal_output: bool,
    parts: BTreeMap<(TextKind, usize), String>,
    annotations: BTreeMap<(usize, usize), Value>,
    unindexed_annotations: Vec<Value>,
    displayed_reasoning: Option<TextKind>,
    encrypted_content: Option<String>,
    function: Option<FunctionState>,
    hosted: Option<HostedState>,
}

pub(super) struct ResponsesStreamReducer {
    provider_id: ProviderId,
    model: ModelId,
    response_id: Option<String>,
    usage: Option<CompletionUsage>,
    budget: StreamAccumulatorBudget,
    output: Vec<OutputState>,
    output_indices: HashMap<usize, usize>,
    output_ids: HashMap<String, usize>,
    call_ids: HashMap<String, usize>,
    anonymous_output: Option<usize>,
    image_format: Option<String>,
    refused: bool,
}

impl ResponsesStreamReducer {
    pub(super) fn new(
        provider_id: ProviderId,
        model: ModelId,
        image_format: Option<String>,
    ) -> Self {
        Self {
            provider_id,
            model,
            image_format,
            response_id: None,
            usage: None,
            budget: new_stream_budget(),
            output: Vec::new(),
            output_indices: HashMap::new(),
            output_ids: HashMap::new(),
            call_ids: HashMap::new(),
            anonymous_output: None,
            refused: false,
        }
    }

    fn slot(
        &mut self,
        index: Option<usize>,
        id: Option<&str>,
        call_id: Option<&str>,
    ) -> Result<usize, ProviderError> {
        let id = id.map(str::trim).filter(|id| !id.is_empty());
        let call_id = call_id.map(str::trim).filter(|id| !id.is_empty());
        let by_index = index.and_then(|index| self.output_indices.get(&index).copied());
        let by_id = id.and_then(|id| self.output_ids.get(id).copied());
        let by_call = call_id.and_then(|id| self.call_ids.get(id).copied());
        let mut slots = [by_index, by_id, by_call].into_iter().flatten();
        let slot = if let Some(slot) = slots.next() {
            if slots.any(|other| other != slot)
                || index
                    .zip(self.output[slot].output_index)
                    .is_some_and(|(index, previous)| index != previous)
            {
                return Err(malformed_response(
                    self.provider_id.as_ref(),
                    "Responses output item changed identity or index",
                ));
            }
            slot
        } else {
            charge_stream(
                self.provider_id.as_ref(),
                &mut self.budget,
                std::mem::size_of::<OutputState>(),
            )?;
            let slot = self.output.len();
            self.output.push(OutputState::default());
            slot
        };
        if let Some(index) = index {
            self.output_indices.insert(index, slot);
            self.output[slot].output_index = Some(index);
        }
        self.output[slot].has_wire_identity |= id.is_some() || call_id.is_some();
        if let Some(id) = id
            && by_id.is_none()
        {
            charge_stream(self.provider_id.as_ref(), &mut self.budget, id.len())?;
            self.output_ids.insert(id.to_owned(), slot);
        }
        if let Some(id) = call_id
            && by_call.is_none()
        {
            charge_stream(self.provider_id.as_ref(), &mut self.budget, id.len())?;
            self.call_ids.insert(id.to_owned(), slot);
        }
        Ok(slot)
    }

    fn terminal_slot(
        &mut self,
        index: usize,
        item: &OpenAiOutputItem,
    ) -> Result<usize, ProviderError> {
        let id = item
            .id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty());
        let call_id = item
            .call_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty());
        let has_identity = id.is_some() || call_id.is_some();
        let matches_identity = id.is_some_and(|id| self.output_ids.contains_key(id))
            || call_id.is_some_and(|id| self.call_ids.contains_key(id));
        // Omitted provisional items can shift final output indices. Match wire
        // identities first and use position only where it cannot conflate two identities.
        let match_position = !matches_identity
            && self.output_indices.get(&index).is_some_and(|&slot| {
                let previous = &self.output[slot];
                !previous.in_terminal_output
                    && !(previous.has_wire_identity && has_identity)
                    && previous.function.is_some() == (item.kind == "function_call")
            });
        let slot = self.slot(match_position.then_some(index), id, call_id)?;
        let output = &mut self.output[slot];
        if output.in_terminal_output {
            return Err(malformed_response(
                self.provider_id.as_ref(),
                "Responses terminal output repeated an item",
            ));
        }
        output.in_terminal_output = true;
        output.output_index = Some(index);
        if item.kind != "function_call" {
            output.function = None;
        }
        Ok(slot)
    }

    fn content_slot(
        &mut self,
        index: Option<usize>,
        id: Option<&str>,
    ) -> Result<usize, ProviderError> {
        if index.is_some() || id.is_some_and(|id| !id.trim().is_empty()) {
            return self.slot(index, id, None);
        }
        if let Some(slot) = self.anonymous_output {
            return Ok(slot);
        }
        let slot = self.slot(None, None, None)?;
        self.anonymous_output = Some(slot);
        Ok(slot)
    }

    fn text(
        &mut self,
        slot: usize,
        part: (TextKind, usize),
        text: String,
        snapshot: bool,
        events: &mut Vec<CompletionStreamEvent>,
    ) -> Result<(), ProviderError> {
        if text.is_empty() {
            return Ok(());
        }
        let (kind, _) = part;
        // Some compatible streams omit coordinates on text deltas. Match a
        // later indexed snapshot by its delivered prefix before emitting it.
        if snapshot
            && let Some(anonymous) = self.anonymous_output.filter(|anonymous| *anonymous != slot)
            && let Some(prefix) = self.output[anonymous].parts.get(&part)
            && text.strip_prefix(prefix.as_str()).is_some_and(|suffix| {
                self.output[slot]
                    .parts
                    .get(&part)
                    .is_none_or(|current| suffix.starts_with(current.as_str()))
            })
            && let Some(prefix) = self.output[anonymous].parts.remove(&part)
        {
            let output = &mut self.output[slot];
            output.parts.entry(part).or_default().insert_str(0, &prefix);
            if kind.is_reasoning() {
                output.displayed_reasoning.get_or_insert(kind);
            }
        }
        let output = &mut self.output[slot];
        let current = output.parts.entry(part).or_default();
        let delta = if snapshot {
            text.strip_prefix(current.as_str()).ok_or_else(|| {
                malformed_response(
                    self.provider_id.as_ref(),
                    "Responses text snapshot disagreed with streamed text",
                )
            })?
        } else {
            text.as_str()
        };
        if delta.is_empty() {
            return Ok(());
        }
        charge_stream(self.provider_id.as_ref(), &mut self.budget, delta.len())?;
        current.push_str(delta);

        if kind.is_reasoning() {
            if *output.displayed_reasoning.get_or_insert(kind) == kind {
                events.push(CompletionStreamEvent::ThinkingDelta {
                    provider_id: self.provider_id.clone(),
                    model: self.model.clone(),
                    delta: delta.to_owned(),
                });
            }
        } else {
            self.refused |= kind == TextKind::Refusal;
            events.push(CompletionStreamEvent::TextDelta {
                provider_id: self.provider_id.clone(),
                model: self.model.clone(),
                delta: delta.to_owned(),
            });
        }
        Ok(())
    }

    fn annotation(
        &mut self,
        slot: usize,
        content: usize,
        index: Option<usize>,
        value: Value,
    ) -> Result<(), ProviderError> {
        charge_json(self.provider_id.as_ref(), &mut self.budget, &value)?;
        let output = &mut self.output[slot];
        if let Some(index) = index {
            output.annotations.insert((content, index), value);
        } else {
            output.unindexed_annotations.push(value);
        }
        Ok(())
    }

    fn content_part(
        &mut self,
        slot: usize,
        index: usize,
        part: OpenAiOutputContent,
        reasoning: bool,
        events: &mut Vec<CompletionStreamEvent>,
    ) -> Result<(), ProviderError> {
        let (kind, text) = if reasoning {
            (TextKind::Reasoning, part.text)
        } else if part.kind.as_deref() == Some("refusal") || part.refusal.is_some() {
            self.refused = true;
            (TextKind::Refusal, part.refusal.or(part.text))
        } else {
            (TextKind::Output, part.text)
        };
        if let Some(text) = text {
            self.text(slot, (kind, index), text, true, events)?;
        }
        for (annotation_index, annotation) in part.annotations.into_iter().flatten().enumerate() {
            self.annotation(slot, index, Some(annotation_index), annotation)?;
        }
        Ok(())
    }

    fn item(
        &mut self,
        slot: usize,
        output_index: Option<usize>,
        item: OpenAiOutputItem,
        source: OutputItemSource,
        events: &mut Vec<CompletionStreamEvent>,
    ) -> Result<(), ProviderError> {
        let added = matches!(source, OutputItemSource::Added);
        if item.is_hosted_tool() {
            let terminal = item.status.as_deref().map_or(!added, |status| {
                matches!(status, "completed" | "failed" | "incomplete" | "cancelled")
            });
            let stream_key =
                responses_provider_native_tool_stream_key(item.id.as_deref(), output_index)
                    .unwrap_or_else(|| format!("output:{slot}"));
            let payload = item.into_hosted_payload();
            charge_json(self.provider_id.as_ref(), &mut self.budget, &payload)?;
            let hosted = self.output[slot].hosted.get_or_insert_with(|| HostedState {
                stream_key,
                payload: None,
                terminal: false,
            });
            if hosted.payload.is_none()
                && added
                && !terminal
                && let Some(started) = responses_provider_native_tool_event(
                    &self.provider_id,
                    &self.model,
                    hosted.stream_key.clone(),
                    true,
                    &payload,
                    self.image_format.as_deref(),
                )?
            {
                events.push(started);
            }
            hosted.payload = utils::merge_provider_metadata(hosted.payload.take(), Some(payload));
            hosted.terminal = terminal;
            return Ok(());
        }
        if item.kind == "function_call" {
            let function = self.output[slot]
                .function
                .get_or_insert_with(FunctionState::default);
            charge_stream(
                self.provider_id.as_ref(),
                &mut self.budget,
                string_len(&item.arguments) + string_len(&item.name) + string_len(&item.namespace),
            )?;
            function.update_identity(item.call_id, item.name, item.namespace);
            if let Some(status) = item.status.as_deref() {
                match status {
                    "completed" => function.ready = Some(true),
                    "incomplete" | "failed" | "cancelled" => function.ready = Some(false),
                    _ if !added => function.ready = Some(false),
                    _ => {}
                }
            } else if matches!(
                source,
                OutputItemSource::Terminal {
                    response_complete: true
                }
            ) {
                function.ready.get_or_insert(true);
            }
            if !added || function.ready == Some(true) {
                function.final_arguments_seen = true;
                if let Some(arguments) = item.arguments {
                    function.arguments = arguments;
                    function.item_arguments_seen = true;
                }
            } else if let Some(arguments) = item.arguments
                && function.arguments.is_empty()
                && arguments.trim() != "{}"
            {
                function.arguments = arguments;
            }
            return Ok(());
        }

        if item.kind == "reasoning" {
            if let Some(encrypted) = item
                .encrypted_content
                .filter(|value| !value.trim().is_empty())
            {
                charge_stream(self.provider_id.as_ref(), &mut self.budget, encrypted.len())?;
                self.output[slot].encrypted_content = Some(encrypted);
            }
            for (index, part) in item.summary.into_iter().flatten().enumerate() {
                if let Some(text) = part.text {
                    self.text(slot, (TextKind::Summary, index), text, true, events)?;
                }
            }
        }
        for (index, part) in item.content.into_iter().flatten().enumerate() {
            self.content_part(slot, index, part, item.kind == "reasoning", events)?;
        }
        Ok(())
    }

    pub(super) fn apply(
        &mut self,
        mut event: ResponsesStreamEvent,
        event_name: Option<String>,
        events: &mut Vec<CompletionStreamEvent>,
    ) -> Result<bool, ProviderError> {
        event.kind = event.kind.or(event_name);
        event.check_error(self.provider_id.as_ref())?;
        if let Some(status) = event.terminal_status(self.provider_id.as_ref())? {
            let mut response = event.response.unwrap_or_default();
            response.id = response.id.or(event.id);
            response.model = response.model.or(event.model);
            response.usage = response.usage.or(event.usage);
            response.output_text = response.output_text.or(event.output_text);
            response.refusal = response.refusal.or(event.refusal);
            self.finish(response, Some(status), event.stop_reason.as_deref(), events)?;
            return Ok(true);
        }

        self.observe_response(event.id, event.model, event.usage);
        if let Some(response) = event.response {
            self.observe_response(response.id, response.model, response.usage);
        }
        let no_coordinates = event.item_id.is_none() && event.call_id.is_none();
        let content_index = event.content_index.unwrap_or(0);
        let kind = event.kind.as_deref();
        match kind {
            Some("response.output_item.added" | "response.output_item.done") => {
                let item = event.item.ok_or_else(|| {
                    malformed_response(
                        self.provider_id.as_ref(),
                        "Responses output event has no item",
                    )
                })?;
                let output_index = event
                    .output_index
                    .or((item.id.is_none() && item.call_id.is_none()).then_some(0));
                let slot = self.slot(output_index, item.id.as_deref(), item.call_id.as_deref())?;
                let source = if kind == Some("response.output_item.added") {
                    OutputItemSource::Added
                } else {
                    OutputItemSource::Done
                };
                self.item(slot, output_index, item, source, events)?;
            }
            Some(
                "response.function_call_arguments.delta" | "response.function_call_arguments.done",
            ) => {
                if event.output_index.is_none() && no_coordinates {
                    return Err(malformed_response(
                        self.provider_id.as_ref(),
                        "Responses function arguments have no output item identity",
                    ));
                }
                let slot = self.slot(
                    event.output_index,
                    event.item_id.as_deref(),
                    event.call_id.as_deref(),
                )?;
                let snapshot = kind == Some("response.function_call_arguments.done");
                let arguments = (if snapshot {
                    event.arguments
                } else {
                    event.delta
                })
                .ok_or_else(|| {
                    malformed_response(
                        self.provider_id.as_ref(),
                        "Responses function arguments event has no arguments",
                    )
                })?;
                charge_stream(
                    self.provider_id.as_ref(),
                    &mut self.budget,
                    arguments.len() + string_len(&event.name) + string_len(&event.namespace),
                )?;
                let function = self.output[slot]
                    .function
                    .get_or_insert_with(FunctionState::default);
                function.update_identity(event.call_id, event.name, event.namespace);
                if snapshot && !function.item_arguments_seen {
                    function.arguments = arguments;
                    function.final_arguments_seen = true;
                } else if !snapshot && !function.final_arguments_seen {
                    function.arguments.push_str(&arguments);
                }
            }
            Some("response.content_part.added" | "response.content_part.done") => {
                if let Some(part) = event.part {
                    let slot = self.content_slot(event.output_index, event.item_id.as_deref())?;
                    self.content_part(slot, content_index, part, false, events)?;
                }
            }
            Some("response.output_text.annotation.added") => {
                if let Some(annotation) = event.annotation {
                    let slot = self.content_slot(event.output_index, event.item_id.as_deref())?;
                    self.annotation(slot, content_index, event.annotation_index, annotation)?;
                }
            }
            kind => {
                let (part, text, snapshot) = match kind {
                    Some("response.output_text.delta" | "response.text.delta") => {
                        ((TextKind::Output, content_index), event.delta, false)
                    }
                    Some("response.output_text.done" | "response.text.done") => {
                        ((TextKind::Output, content_index), event.text, true)
                    }
                    Some("response.refusal.delta") => {
                        ((TextKind::Refusal, content_index), event.delta, false)
                    }
                    Some("response.refusal.done") => (
                        (TextKind::Refusal, content_index),
                        event.refusal.or(event.text),
                        true,
                    ),
                    Some("response.reasoning_summary_text.delta") => (
                        (TextKind::Summary, event.summary_index.unwrap_or(0)),
                        event.delta,
                        false,
                    ),
                    Some("response.reasoning_summary_text.done") => (
                        (TextKind::Summary, event.summary_index.unwrap_or(0)),
                        event.text,
                        true,
                    ),
                    Some("response.reasoning_text.delta" | "response.reasoning.delta") => {
                        ((TextKind::Reasoning, content_index), event.delta, false)
                    }
                    Some("response.reasoning_text.done" | "response.reasoning.done") => {
                        ((TextKind::Reasoning, content_index), event.text, true)
                    }
                    None | Some("message") => (
                        (TextKind::Output, content_index),
                        event.output_text.or(event.delta),
                        false,
                    ),
                    _ => ((TextKind::Output, content_index), event.output_text, false),
                };
                if let Some(text) = text {
                    let slot = self.content_slot(event.output_index, event.item_id.as_deref())?;
                    self.text(slot, part, text, snapshot, events)?;
                }
            }
        }
        Ok(false)
    }

    fn observe_response(
        &mut self,
        id: Option<String>,
        model: Option<String>,
        usage: Option<OpenAiUsage>,
    ) {
        if let Some(id) = utils::normalize_optional_text(id) {
            self.response_id = Some(id);
        }
        if let Some(model) = model.and_then(|model| ModelId::try_new(model).ok()) {
            self.model = model;
        }
        if let Some(usage) = OpenAiTransport::map_usage(usage) {
            self.usage = Some(usage);
        }
    }

    pub(super) fn project_unary(
        &mut self,
        response: OpenAiResponsesResponse,
        events: &mut Vec<CompletionStreamEvent>,
    ) -> Result<(), ProviderError> {
        response.validate_unary_status(self.provider_id.as_ref())?;
        let status = match response.status.as_deref() {
            Some("completed") => Some(TerminalStatus::Completed),
            Some("incomplete") => Some(TerminalStatus::Incomplete),
            _ => None,
        };
        self.finish(response, status, None, events)
    }

    fn reconcile_aggregate(
        &mut self,
        kind: TextKind,
        text: &str,
        events: &mut Vec<CompletionStreamEvent>,
    ) -> Result<(), ProviderError> {
        let mut remaining = text;
        let mut outputs = self.output.iter().collect::<Vec<_>>();
        outputs.sort_by_key(|output| output.output_index.unwrap_or(usize::MAX));
        for output in outputs {
            for (&(part, _), current) in &output.parts {
                if part == kind {
                    remaining = remaining.strip_prefix(current.as_str()).ok_or_else(|| {
                        malformed_response(
                            self.provider_id.as_ref(),
                            "Responses aggregate text disagreed with streamed text",
                        )
                    })?;
                }
            }
        }
        if !remaining.is_empty() {
            charge_stream(self.provider_id.as_ref(), &mut self.budget, remaining.len())?;
            events.push(CompletionStreamEvent::TextDelta {
                provider_id: self.provider_id.clone(),
                model: self.model.clone(),
                delta: remaining.to_owned(),
            });
        }
        self.refused |= kind == TextKind::Refusal && !text.is_empty();
        Ok(())
    }

    fn finish(
        &mut self,
        response: OpenAiResponsesResponse,
        status: Option<TerminalStatus>,
        stop_reason: Option<&str>,
        events: &mut Vec<CompletionStreamEvent>,
    ) -> Result<(), ProviderError> {
        let explicit_reason = CompletionFinishReason::from_provider(
            response
                .finish_reason(status == Some(TerminalStatus::Incomplete))
                .or(stop_reason),
        );
        self.observe_response(response.id, response.model, response.usage);
        let mut indexed_text = false;
        let mut indexed_refusal = false;
        let has_terminal_output = response.output.is_some();
        let source = OutputItemSource::Terminal {
            response_complete: status != Some(TerminalStatus::Incomplete),
        };
        for (index, item) in response.output.into_iter().flatten().enumerate() {
            if item.kind != "reasoning" {
                for part in item.content.iter().flatten() {
                    indexed_refusal |= part.refusal.as_ref().is_some_and(|text| !text.is_empty())
                        || (part.kind.as_deref() == Some("refusal")
                            && part.text.as_ref().is_some_and(|text| !text.is_empty()));
                    indexed_text |= part.kind.as_deref() != Some("refusal")
                        && part.refusal.is_none()
                        && part.text.as_ref().is_some_and(|text| !text.is_empty());
                }
            }
            let slot = self.terminal_slot(index, &item)?;
            self.item(slot, Some(index), item, source, events)?;
        }
        if !indexed_text
            && let Some(text) = response
                .output_text
                .as_deref()
                .filter(|text| !text.is_empty())
        {
            self.reconcile_aggregate(TextKind::Output, text, events)?;
        }
        if !indexed_refusal
            && let Some(refusal) = response.refusal.as_deref().filter(|text| !text.is_empty())
        {
            self.reconcile_aggregate(TextKind::Refusal, refusal, events)?;
        }

        let mut output = std::mem::take(&mut self.output);
        output.sort_by_key(|item| item.output_index.unwrap_or(usize::MAX));
        let mut reasoning_items = Vec::new();
        let mut annotations = response.annotations.unwrap_or_default();
        let mut saw_tool_call = false;
        for (slot, item) in output.into_iter().enumerate() {
            let mut summary = Vec::new();
            let mut content = Vec::new();
            for ((kind, _), text) in item.parts {
                match kind {
                    TextKind::Reasoning => content.push(text),
                    TextKind::Summary => summary.push(text),
                    _ => {}
                }
            }
            if let Some(reasoning) =
                responses_reasoning_item(item.encrypted_content, summary, content)
            {
                reasoning_items.push(reasoning);
            }
            annotations.extend(
                item.annotations
                    .into_values()
                    .chain(item.unindexed_annotations),
            );

            if let Some(function) = item.function
                && (!has_terminal_output || item.in_terminal_output)
                && function.ready == Some(true)
            {
                let id =
                    responses_output_call_id(function.call_id.as_deref()).ok_or_else(|| {
                        malformed_response(
                            self.provider_id.as_ref(),
                            "OpenAI Responses function call has no valid call_id",
                        )
                    })?;
                let name = function.name.ok_or_else(|| {
                    malformed_response(
                        self.provider_id.as_ref(),
                        "OpenAI Responses function call has no name",
                    )
                })?;
                let name = responses_model_tool_name(function.namespace.as_deref(), &name);
                saw_tool_call = true;
                // The terminal snapshot decides whether this call can run. Even
                // a partial call can have deltas that parse as a full JSON object.
                events.push(CompletionStreamEvent::ToolCallSnapshot {
                    provider_id: self.provider_id.clone(),
                    model: self.model.clone(),
                    stream_key: item
                        .output_index
                        .map_or_else(|| format!("output:{slot}"), |index| format!("idx:{index}")),
                    id: Some(id),
                    name: Some(name),
                    arguments_json: function.arguments,
                    authoritative: true,
                });
            }
            if let Some(hosted) = item.hosted
                && hosted.terminal
                && let Some(payload) = hosted.payload
                && let Some(event) = responses_provider_native_tool_event(
                    &self.provider_id,
                    &self.model,
                    hosted.stream_key,
                    false,
                    &payload,
                    self.image_format.as_deref(),
                )?
            {
                events.push(event);
            }
        }

        let reason = explicit_reason
            .filter(|reason| {
                status != Some(TerminalStatus::Incomplete)
                    || *reason != CompletionFinishReason::Stop
            })
            .or_else(|| {
                if status == Some(TerminalStatus::Incomplete) {
                    Some(CompletionFinishReason::Other("incomplete".to_owned()))
                } else if status == Some(TerminalStatus::Completed) {
                    Some(CompletionFinishReason::Stop)
                } else {
                    None
                }
            });
        let mut metadata = utils::response_id_metadata(self.response_id.take());
        if !reasoning_items.is_empty() {
            metadata = utils::merge_provider_metadata(
                metadata,
                Some(json!({
                    "openai_reasoning_items": reasoning_items,
                })),
            );
        }
        events.push(CompletionStreamEvent::Completed {
            provider_id: self.provider_id.clone(),
            model: self.model.clone(),
            finish_reason: finish_reason_with_refusal(reason, self.refused, saw_tool_call),
            usage: self.usage.take(),
            provider_metadata: metadata_with_annotations(metadata, annotations),
            end_turn: response.end_turn,
        });
        Ok(())
    }
}

fn string_len(value: &Option<String>) -> usize {
    value.as_ref().map_or(0, String::len)
}

#[cfg(test)]
mod tests {
    use super::*;
    use agena_provider::ProviderErrorKind;

    fn reducer() -> ResponsesStreamReducer {
        ResponsesStreamReducer::new(
            ProviderId::new("fixture"),
            ModelId::new("requested-model"),
            Some("webp".to_owned()),
        )
    }

    fn apply(
        reducer: &mut ResponsesStreamReducer,
        events: &mut Vec<CompletionStreamEvent>,
        value: Value,
    ) -> Result<bool, ProviderError> {
        reducer.apply(serde_json::from_value(value).unwrap(), None, events)
    }

    #[test]
    fn final_envelope_reconciles_indexed_output_and_gates_functions() {
        let mut reducer = reducer();
        let mut events = Vec::new();
        let citation = json!({
            "type": "url_citation", "url": "https://example.test/source", "start_index": 0, "end_index": 6,
        });
        for event in [
            json!({"type": "response.output_text.delta", "content_index": 0, "delta": "Answer"}),
            json!({"type": "response.output_text.annotation.added", "output_index": 1, "content_index": 0,
                "annotation_index": 0, "annotation": citation}),
            json!({"type": "response.function_call_arguments.delta", "output_index": 2,
                "item_id": "fc_2", "delta": "{\"initial\":1}"}),
            json!({"type": "response.function_call_arguments.done", "output_index": 3,
                "call_id": "call_3", "name": "fixture", "arguments": "{}"}),
            json!({"type": "response.output_item.done", "output_index": 4,
                "item": {"type": "image_generation_call", "id": "ig_4", "status": "completed"}}),
        ] {
            assert!(!apply(&mut reducer, &mut events, event).unwrap());
        }
        assert!(
            matches!(events.as_slice(), [CompletionStreamEvent::TextDelta { delta, .. }] if delta == "Answer")
        );
        let file = json!({"type": "container_file_citation", "container_id": "ctr_a", "file_id": "cfile_a", "filename": "report.txt"});
        let terminal = json!({
            "type": "response.completed",
            "response": {
                "status": "completed", "id": "resp_1", "model": " ", "end_turn": false,
                "usage": {"input_tokens": 10, "output_tokens": 5, "total_tokens": 15},
                "output": [
                    {"type":"reasoning", "encrypted_content":"opaque", "summary":[{"type":"summary_text", "text":"reasoned"}]},
                    {"type":"message", "content":[
                        {"type":"output_text", "text":"Answer with detail", "annotations":[citation, file]},
                        {"type":"output_text", "text":" from final part"},
                    ]},
                    {"type":"function_call", "id":"fc_2", "call_id":"call_2", "name":"fixture",
                        "arguments":"{}", "status":"completed"},
                    {"type":"function_call", "call_id":"call_3", "name":"fixture",
                        "arguments":"{}", "status":"incomplete"},
                    {"type":"image_generation_call", "id":"ig_4", "status":"completed", "result":"AAAA"},
                ],
            }
        });
        assert!(apply(&mut reducer, &mut events, terminal).unwrap());

        let text = events
            .iter()
            .filter_map(|event| match event {
                CompletionStreamEvent::TextDelta { delta, .. } => Some(delta.as_str()),
                _ => None,
            })
            .collect::<String>();
        assert_eq!(text, "Answer with detail from final part");
        let snapshots = events
            .iter()
            .filter_map(|event| match event {
                CompletionStreamEvent::ToolCallSnapshot {
                    id,
                    arguments_json,
                    authoritative,
                    ..
                } => Some((id.as_deref(), arguments_json.as_str(), *authoritative)),
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(snapshots, [(Some("call_2"), "{}", true)]);
        let artifacts = events
            .iter()
            .filter_map(|event| match event {
                CompletionStreamEvent::ProviderNativeToolCallCompleted { blocks, .. } => {
                    Some(blocks.as_slice())
                }
                _ => None,
            })
            .flatten()
            .collect::<Vec<_>>();
        assert!(
            matches!(artifacts.as_slice(), [agena_provider::ProviderNativeToolOutputBlock::Media { artifact, .. }]
            if artifact.mime == "image/webp" && artifact.name.as_deref() == Some("generated-image.webp"))
        );
        let Some(CompletionStreamEvent::Completed {
            model,
            finish_reason,
            usage,
            provider_metadata: Some(metadata),
            end_turn,
            ..
        }) = events.last()
        else {
            panic!("expected the validated completed event");
        };
        assert_eq!(model.as_ref(), "requested-model");
        assert_eq!(*finish_reason, Some(CompletionFinishReason::ToolCalls));
        assert_eq!(usage.as_ref().map(CompletionUsage::total_tokens), Some(15));
        assert_eq!(*end_turn, Some(false));
        assert_eq!(metadata["annotations"], json!([citation, file]));
        assert_eq!(
            metadata["openai_reasoning_items"][0]["encrypted_content"],
            "opaque"
        );
    }

    #[test]
    fn terminal_output_excludes_omitted_calls_and_fallback_requires_completed_items() {
        let provisional = json!({"type":"function_call","id":"fc_partial","call_id":"call_partial",
            "name":"tools_call","status":"in_progress","arguments":"{}"});
        let completed = json!({"type":"function_call","id":"fc_ready","call_id":"call_ready",
            "name":"tools_call","status":"completed","arguments":"{\"ready\":true}"});
        let new_final = json!({"type":"function_call","id":"fc_final","call_id":"call_final",
            "name":"tools_call","arguments":"{\"final\":true}"});
        for (output, expected, finish) in [
            (
                None,
                Some(("call_ready", r#"{"ready":true}"#)),
                CompletionFinishReason::ToolCalls,
            ),
            (Some(json!([])), None, CompletionFinishReason::Stop),
            (
                Some(json!([completed])),
                Some(("call_ready", r#"{"ready":true}"#)),
                CompletionFinishReason::ToolCalls,
            ),
            (
                Some(json!([new_final])),
                Some(("call_final", r#"{"final":true}"#)),
                CompletionFinishReason::ToolCalls,
            ),
        ] {
            let mut reducer = reducer();
            let mut events = Vec::new();
            for event in [
                json!({"type":"response.output_item.added","output_index":0,"item":provisional}),
                json!({"type":"response.function_call_arguments.done","output_index":0,"item_id":"fc_partial","arguments":"{}"}),
                json!({"type":"response.output_item.done","output_index":1,"item":completed}),
                json!({"type":"response.output_item.done","output_index":2,"item":{
                    "type":"function_call","call_id":"call_without_status","name":"tools_call","arguments":"{}",
                }}),
            ] {
                assert!(!apply(&mut reducer, &mut events, event).unwrap());
            }
            assert!(events.is_empty());
            let mut response = json!({"status":"completed"});
            if let Some(output) = output {
                response["output"] = output;
            }
            assert!(
                apply(
                    &mut reducer,
                    &mut events,
                    json!({"type":"response.completed","response":response})
                )
                .unwrap()
            );
            let snapshots = events
                .iter()
                .filter_map(|event| match event {
                    CompletionStreamEvent::ToolCallSnapshot {
                        id,
                        arguments_json,
                        authoritative,
                        ..
                    } => {
                        assert!(*authoritative);
                        Some((id.as_deref().unwrap(), arguments_json.as_str()))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>();
            assert_eq!(snapshots, expected.into_iter().collect::<Vec<_>>());
            assert!(
                matches!(events.last(), Some(CompletionStreamEvent::Completed {finish_reason: Some(reason),..}) if *reason == finish)
            );
        }
    }

    #[test]
    fn responses_done_requires_an_authoritative_success_or_incomplete_status() {
        for (status, kind) in [
            (Value::Null, ProviderErrorKind::MalformedResponse),
            (json!("in_progress"), ProviderErrorKind::MalformedResponse),
            (json!("failed"), ProviderErrorKind::Unavailable),
            (json!("cancelled"), ProviderErrorKind::Unavailable),
        ] {
            let mut reducer = reducer();
            let mut events = Vec::new();
            assert!(!apply(&mut reducer, &mut events, json!({
                "type":"response.output_item.done", "output_index":0,
                "item":{"type":"message","content":[{"type":"output_text","text":"Partial"}]},
            })).unwrap());
            let error = apply(
                &mut reducer,
                &mut events,
                json!({
                    "type": "response.done", "response": {"status": status},
                }),
            )
            .unwrap_err();
            assert_eq!(error.provider_error_kind(), Some(kind));
            assert!(matches!(
                events.as_slice(),
                [CompletionStreamEvent::TextDelta { .. }]
            ));
        }
    }

    #[test]
    fn incomplete_response_uses_its_incomplete_reason() {
        let mut reducer = reducer();
        let mut events = Vec::new();
        assert!(
            apply(
                &mut reducer,
                &mut events,
                json!({
                    "type": "response.incomplete",
                    "response": {"status":"incomplete", "stop_reason":"stop",
                        "incomplete_details":{"reason":"max_output_tokens"}},
                })
            )
            .unwrap()
        );
        assert!(matches!(
            events.as_slice(),
            [CompletionStreamEvent::Completed {
                finish_reason: Some(CompletionFinishReason::Length),
                ..
            }]
        ));
    }

    #[test]
    fn refusal_snapshots_project_only_the_missing_suffix() {
        let mut reducer = reducer();
        let mut events = Vec::new();
        for event in [
            json!({"type":"response.refusal.delta","item_id":"msg_0","content_index":0,"delta":"Cannot"}),
            json!({"type":"response.refusal.done","output_index":0,"item_id":"msg_0","content_index":0,"refusal":"Cannot help"}),
        ] {
            assert!(!apply(&mut reducer, &mut events, event).unwrap());
        }
        assert!(apply(&mut reducer, &mut events, json!({
            "type":"response.done","response":{"status":"completed","output":[
                {"type":"message","id":"msg_0","content":[{"type":"refusal","refusal":"Cannot help"}]}
            ]},
        })).unwrap());
        assert!(matches!(events.as_slice(), [
            CompletionStreamEvent::TextDelta { delta: prefix, .. },
            CompletionStreamEvent::TextDelta { delta: suffix, .. },
            CompletionStreamEvent::Completed { finish_reason: Some(CompletionFinishReason::Refusal), .. },
        ] if prefix == "Cannot" && suffix == " help"));
    }
}
