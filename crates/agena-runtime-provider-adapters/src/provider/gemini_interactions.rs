//! Adapter for Google's Gemini Interactions API (`POST <base_url>/interactions`).

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ops::Range,
    pin::Pin,
};

use agena_domain::{
    AGENA_USER_AGENT, AttachmentItem, AttachmentKind, AttachmentSource, Model, ModelId, ProviderId,
    Role, ThinkingDisplay, ThinkingRequest,
};
use agena_provider::{
    CapabilityFamily, CompletionFinishReason, CompletionInputRun, CompletionInputToolResultStatus,
    CompletionRequest, CompletionStreamEvent, GEMINI_SKIP_THOUGHT_SIGNATURE,
    GeminiInteractionsGenerationConfig, GeminiInteractionsTool, GeminiInteractionsUsage,
    GeminiModelListResponse, PromptCacheShape, ProviderErrorKind, ResponseFormat,
    gemini_interactions_finish_reason, gemini_interactions_thinking_level,
    gemini_interactions_usage_to_completion,
};
use agena_runtime_provider::{
    StreamAccumulatorBudget,
    provider::media_input::{self, MediaProtocol},
};
use async_trait::async_trait;
use futures_core::Stream;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{
    ProviderError,
    provider::{
        CompletionResponse, ManagedCredential, ModelRuntime,
        gemini::{
            GeminiAuthMode,
            protocol::{
                GoogleHttpRequest, GoogleRpcCode, GoogleRpcError, media_markdown_label,
                normalize_google_base_url, supports_model_method, synthetic_call_id,
                valid_file_uri, valid_inline_media_data, valid_media_mime,
            },
        },
        sse, utils, wire_message,
    },
};

const ADAPTER_KIND: &str = "gemini_interactions";
const GEMINI_FINAL_PART_SIGNATURE_KEY: &str = "$final_part";
const REPLAY_STEPS_KEY: &str = "$interactions_steps";

#[derive(Clone)]
/// Options for [`GeminiInteractionsAdapter`].
pub struct GeminiInteractionsAdapterOptions {
    pub auth_header: Option<(String, Option<String>)>,
    pub protocol_path: String,
    pub capability_family: CapabilityFamily,
    pub models_url: Option<String>,
    pub extra_headers: HashMap<String, String>,
}

impl Default for GeminiInteractionsAdapterOptions {
    fn default() -> Self {
        Self {
            auth_header: None,
            protocol_path: String::new(),
            capability_family: CapabilityFamily::Gemini,
            models_url: None,
            extra_headers: HashMap::new(),
        }
    }
}

#[derive(Clone)]
/// Provider adapter speaking Google's stateless Gemini Interactions API (`store: false`, SSE).
pub struct GeminiInteractionsAdapter {
    provider_id: String,
    client: reqwest::Client,
    api_key: ManagedCredential,
    base_url: String,
    protocol_path: String,
    capability_family: CapabilityFamily,
    models_url: Option<String>,
    default_model: ModelId,
    auth: GeminiAuthMode,
    extra_headers: HashMap<String, String>,
}

impl GeminiInteractionsAdapter {
    pub fn new_managed_with_options(
        provider_id: impl Into<String>,
        client: reqwest::Client,
        api_key: ManagedCredential,
        base_url: impl Into<String>,
        default_model: impl Into<String>,
        options: GeminiInteractionsAdapterOptions,
    ) -> Self {
        let mut extra_headers = options.extra_headers;
        utils::ensure_header_case_insensitive(
            &mut extra_headers,
            reqwest::header::USER_AGENT.as_str(),
            || AGENA_USER_AGENT.to_owned(),
        );
        let (name, scheme) = options
            .auth_header
            .unwrap_or_else(|| ("x-goog-api-key".to_owned(), None));

        Self {
            provider_id: provider_id.into(),
            client,
            api_key,
            base_url: normalize_google_base_url(base_url.into()),
            protocol_path: options.protocol_path,
            capability_family: options.capability_family,
            models_url: options.models_url,
            default_model: ModelId::new(default_model.into()),
            auth: GeminiAuthMode::Header { name, scheme },
            extra_headers,
        }
    }

    fn endpoint(&self, path: &str, override_url: Option<&str>) -> Result<String, ProviderError> {
        if path == "models"
            && override_url.is_none()
            && let Some(models_url) = &self.models_url
        {
            return Ok(models_url.clone());
        }
        let base =
            super::authenticated::routed_base(&self.base_url, &self.protocol_path, override_url)?;
        utils::append_provider_url_path(&base, path)
    }

    fn build_interactions_request(
        request: &CompletionRequest,
    ) -> Result<InteractionsRequest, ProviderError> {
        validate_native_tools(request)?;
        let model = request
            .model
            .as_ref()
            .trim_start_matches("models/")
            .to_owned();
        let system_instruction = request
            .system
            .as_ref()
            .filter(|s| !s.trim().is_empty())
            .cloned();

        let mut input = Vec::new();
        for run in &request.turns {
            match run.role {
                Role::System => {
                    let text = wire_message::project_text_lossy(run);
                    if let Some(text) = crate::provider::format_inline_system_reminder(&text) {
                        let mut content = vec![InteractionsContent::Text { text }];
                        flush_user_content(&mut input, &mut content);
                    }
                }
                Role::User => push_user_steps(run, &mut input)?,
                Role::Assistant => push_assistant_steps(run, &mut input)?,
                Role::Tool => push_tool_steps(wire_message::project(run), &mut input)?,
            }
        }

        let tools = request
            .tool_api_functions
            .iter()
            .map(|tool| GeminiInteractionsTool {
                tool_type: "function",
                name: tool.name.clone(),
                description: (!tool.description.trim().is_empty())
                    .then(|| tool.description.clone()),
                parameters: Some(tool.input_schema.clone()),
            })
            .collect();

        let thinking_level = gemini_interactions_thinking_level(&model, request.thinking.as_ref())
            .map(str::to_owned);
        let thinking_summaries = if omit_thinking_summaries(request) {
            Some("none".to_owned())
        } else {
            thinking_level.as_ref().map(|_| "auto".to_owned())
        };
        let gen_config = GeminiInteractionsGenerationConfig {
            thinking_level,
            thinking_summaries,
            max_output_tokens: request.max_output_tokens,
            temperature: request.temperature,
            top_p: request.top_p,
            seed: request.seed,
            stop_sequences: request.stop_sequences.clone(),
            tool_choice: None,
        };
        Ok(InteractionsRequest {
            model,
            store: false,
            stream: true,
            system_instruction,
            tools,
            generation_config: (!gen_config.is_empty()).then_some(gen_config),
            response_format: request
                .response_format
                .as_ref()
                .map(InteractionsResponseFormat::from),
            input,
        })
    }
}

fn validate_native_tools(request: &CompletionRequest) -> Result<(), ProviderError> {
    if !request.provider_native_tools.bindings().is_empty() {
        return Err(ProviderError::Config(
            "gemini_interactions adapter does not currently support provider-hosted native tools; disable provider-hosted tools for this model".to_owned(),
        ));
    }
    Ok(())
}

fn omit_thinking_summaries(request: &CompletionRequest) -> bool {
    matches!(
        request.thinking,
        Some(ThinkingRequest::Adaptive {
            display: Some(ThinkingDisplay::Omitted),
            ..
        })
    )
}

#[async_trait]
impl ModelRuntime for GeminiInteractionsAdapter {
    fn id(&self) -> &str {
        &self.provider_id
    }

    fn default_model(&self) -> &ModelId {
        &self.default_model
    }

    fn capability_family(&self) -> Option<CapabilityFamily> {
        Some(self.capability_family)
    }

    fn validate_media_inputs_for_adapter(
        &self,
        _adapter_id: Option<&agena_domain::AdapterId>,
        _model: &ModelId,
        attachments: &[AttachmentItem],
    ) -> Result<(), ProviderError> {
        media_input::validate(MediaProtocol::Gemini, attachments)?;
        for item in attachments {
            if needs_text_projection(item) {
                validate_text_attachment(item)?;
            }
        }
        Ok(())
    }

    fn validate_provider_native_tools_request(
        &self,
        _adapter_id: Option<&agena_domain::AdapterId>,
        request: &CompletionRequest,
    ) -> Result<(), ProviderError> {
        validate_native_tools(request)
    }

    fn prompt_cache_shape(&self, _model: &ModelId) -> Option<PromptCacheShape> {
        let mut fields = vec![
            ("auth_scope", self.api_key.prompt_cache_scope()),
            ("base_url", self.base_url.clone()),
            ("default_model", self.default_model.to_string()),
            (
                "extra_headers",
                PromptCacheShape::json_field_value(&utils::prompt_cache_header_entries(
                    &self.extra_headers,
                )),
            ),
        ];
        if let GeminiAuthMode::Header { name, scheme } = &self.auth {
            fields.push(("auth_header", name.clone()));
            if let Some(scheme) = scheme {
                fields.push(("auth_scheme", scheme.clone()));
            }
        }
        Some(PromptCacheShape::from_fields(&self.provider_id, fields))
    }

    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        if let Some(models) = crate::provider::authenticated::plugin_models(
            &self.api_key,
            ADAPTER_KIND,
            &self.base_url,
            &self.protocol_path,
        )
        .await?
        {
            return Ok(models);
        }
        let mut next = None;
        let mut pagination = None;
        let headers = utils::configured_request_headers(&self.extra_headers);
        let mut models = Vec::new();
        loop {
            let mut sent_endpoint = String::new();
            let response = GoogleHttpRequest {
                provider: &self.provider_id,
                adapter: ADAPTER_KIND,
                operation: "list_models",
                model: self.default_model.as_ref(),
                headers: &headers,
                body: None,
                sse: false,
            }
            .send(
                &self.client,
                &self.api_key,
                &self.auth,
                |endpoint_override| {
                    sent_endpoint = super::model_pagination::continuation(
                        self.endpoint("models", endpoint_override)?,
                        next.as_deref(),
                    )?;
                    Ok(sent_endpoint.clone())
                },
            )
            .await?;
            let pagination = match &mut pagination {
                Some(pagination) => pagination,
                entry => entry.insert(super::model_pagination::ModelPagination::new(
                    &sent_endpoint,
                )?),
            };
            let mut page: Value = utils::parse_json_response_logged(
                &self.provider_id,
                ADAPTER_KIND,
                "list_models",
                response,
            )
            .await?;
            next = pagination.next_page(&mut page)?;
            let payload: GeminiModelListResponse =
                super::gemini::protocol::parse_gemini_model_list_page(&self.provider_id, page)?;
            models.extend(payload.models.into_iter().filter_map(|model| {
                if !supports_model_method(
                    &model,
                    &["generateContent", "createInteraction", "interactions"],
                ) {
                    return None;
                }
                let metadata = model.metadata();
                let id = ModelId::new(model.name.trim_start_matches("models/"));
                let capabilities = self.model_capabilities(&id);
                Some(Model {
                    provider_id: ProviderId::new(self.provider_id.clone()),
                    adapter_id: None,
                    id,
                    catalog_model_id: None,
                    display_name: model.display_name,
                    native_compaction: true,
                    capabilities,
                    metadata,
                    thinking_modes: Vec::new(),
                    speed_modes: BTreeMap::new(),
                })
            }));
            if next.is_none() {
                break;
            }
        }
        Ok(models)
    }

    #[tracing::instrument(skip_all, fields(provider = %self.provider_id, model = %request.model))]
    async fn complete(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        let model = request.model.clone();
        let stream = self.complete_stream(request).await?;
        utils::aggregate_stream(&self.provider_id, model, stream).await
    }

    #[tracing::instrument(skip_all, fields(provider = %self.provider_id, model = %request.model))]
    async fn complete_stream(
        &self,
        request: CompletionRequest,
    ) -> Result<InteractionsCompletionStream, ProviderError> {
        let model = request.model.clone();
        let omit_summaries = omit_thinking_summaries(&request);
        let extra_headers = self.extra_headers.clone();
        let (body, headers) = utils::prepare_request_with(move || {
            let body = Self::build_interactions_request(&request)?;
            let body =
                utils::prepare_request_body_sync(&body, &request.request_override.body_patch)?;
            let headers = utils::configured_request_headers(&utils::merged_request_headers(
                &extra_headers,
                &request.request_override.headers,
            ));
            Ok((body, headers))
        })
        .await?;
        const OPERATION: &str = "complete_stream.interactions";
        let response = GoogleHttpRequest {
            provider: &self.provider_id,
            adapter: ADAPTER_KIND,
            operation: OPERATION,
            model: model.as_ref(),
            headers: &headers,
            body: Some(&body),
            sse: true,
        }
        .send(
            &self.client,
            &self.api_key,
            &self.auth,
            |endpoint_override| self.endpoint("interactions", endpoint_override),
        )
        .await?;

        utils::adapter_log_http_response_open(
            &self.provider_id,
            ADAPTER_KIND,
            OPERATION,
            response.status(),
            response.headers(),
        );
        let events = sse::typed_json_events::<InteractionsSseEvent>(
            response,
            Some(sse::StreamTrace {
                provider_id: self.provider_id.clone(),
                adapter_kind: ADAPTER_KIND.to_owned(),
                operation: OPERATION.to_owned(),
            }),
        );
        Ok(project_interactions_stream(
            events,
            ProviderId::new(self.provider_id.clone()),
            model,
            omit_summaries,
        ))
    }
}

type InteractionsCompletionStream =
    Pin<Box<dyn Stream<Item = Result<CompletionStreamEvent, ProviderError>> + Send>>;

fn project_interactions_stream(
    mut events: impl Stream<
        Item = Result<
            sse::SseEnvelope<sse::JsonEventPayload<InteractionsSseEvent>>,
            sse::ProviderJsonStreamError,
        >,
    > + Send
    + Unpin
    + 'static,
    provider_id: ProviderId,
    model: ModelId,
    omit_summaries: bool,
) -> InteractionsCompletionStream {
    Box::pin(async_stream::try_stream! {
        let mut state = InteractionsStreamState::new(&provider_id, &model, omit_summaries);
        let mut terminal_status = None;
        while let Some(frame) = events.next().await {
            let frame = frame.map_err(|error| utils::json_stream_error(provider_id.as_ref(), error))?;
            let sse::JsonEventPayload::Event(mut event) = frame.data else { break };
            let event_type = event.event_type.take().or(frame.event).unwrap_or_default();
            if let Some(error) = event.take_error(&event_type) {
                Err(error.stream_error(provider_id.as_ref(), model.as_ref()))?;
            }

            match event_type.as_str() {
                "interaction.start" | "interaction.created" | "interaction.status_update"
                | "interaction.completed" | "interaction.complete" => {
                    let is_complete = matches!(event_type.as_str(), "interaction.completed" | "interaction.complete");
                    let status = state.observe_interaction(event, is_complete)?;
                    if is_complete {
                        terminal_status = status;
                        utils::require_terminal_stream_event(
                            provider_id.as_ref(), "Google Interactions interaction.completed status", terminal_status.is_some(),
                        )?;
                        break;
                    }
                }
                "step.start" | "content.start" => {
                    let Some(step) = event.step else { continue };
                    if let Some(output) = state.start_step(event.index, step)? {
                        yield output;
                    }
                }
                "step.delta" | "content.delta" => {
                    let Some(delta) = event.delta else { continue };
                    if let Some(output) = state.step_delta(event.index, delta)? {
                        yield output;
                    }
                }
                "step.stop" | "content.stop" => {
                    state.update_usage(event.usage);
                    let Some(index) = event.index else { continue };
                    if let Some(output) = state.stop_step(index)? {
                        yield output;
                    }
                }
                _ => {}
            }
        }

        utils::require_terminal_stream_event(
            provider_id.as_ref(), "Google Interactions", terminal_status.is_some(),
        )?;
        yield state.finish(terminal_status.as_deref().expect("terminal status validated"))?;
    })
}

struct InteractionsStreamState<'a> {
    provider_id: &'a ProviderId,
    model: &'a ModelId,
    omit_summaries: bool,
    active_steps: HashMap<usize, ActiveStep>,
    replay_steps: BTreeMap<usize, ReplayStep>,
    call_ids: HashSet<String>,
    thought_signatures: Map<String, Value>,
    budget: StreamAccumulatorBudget,
    text_offset: usize,
    thought_offset: usize,
    response_id: Option<String>,
    usage: Option<GeminiInteractionsUsage>,
}

impl<'a> InteractionsStreamState<'a> {
    fn new(provider_id: &'a ProviderId, model: &'a ModelId, omit_summaries: bool) -> Self {
        Self {
            provider_id,
            model,
            omit_summaries,
            active_steps: HashMap::new(),
            replay_steps: BTreeMap::new(),
            call_ids: HashSet::new(),
            thought_signatures: Map::new(),
            budget: StreamAccumulatorBudget::new(8 * 1024 * 1024, 4096),
            text_offset: 0,
            thought_offset: 0,
            response_id: None,
            usage: None,
        }
    }

    fn start_step(
        &mut self,
        index: Option<usize>,
        step: InteractionsWireStepStart,
    ) -> Result<Option<CompletionStreamEvent>, ProviderError> {
        let Some(index) = index else {
            if step.step_type == "function_call" {
                return Err(
                    self.tool_error("Google Interactions function_call step is missing an index")
                );
            }
            return Ok(None);
        };
        if self.active_steps.contains_key(&index) || self.replay_steps.contains_key(&index) {
            return Err(self.tool_error(format!(
                "Google Interactions started step {index} more than once"
            )));
        }

        let (active, output) = match step.step_type.as_str() {
            "thought" => {
                let signature = step.signature.unwrap_or_default();
                self.charge(signature.len(), 1)?;
                (
                    ActiveStep::Thought {
                        signature,
                        spans: TranscriptSpans::default(),
                    },
                    None,
                )
            }
            "model_output" | "text" | "image" | "audio" => {
                self.charge(0, 1)?;
                (
                    ActiveStep::ModelOutput {
                        spans: TranscriptSpans::default(),
                    },
                    None,
                )
            }
            "function_call" => {
                let id = utils::normalize_optional_text(step.id).unwrap_or_else(synthetic_call_id);
                let name = utils::normalize_optional_text(step.name).ok_or_else(|| {
                    self.tool_error("Google Interactions function_call step is missing a name")
                })?;
                let initial_arguments = argument_text(step.arguments).unwrap_or_default();
                let signature = step.signature.unwrap_or_default();
                self.charge(
                    id.len()
                        .saturating_add(name.len())
                        .saturating_add(initial_arguments.len())
                        .saturating_add(signature.len()),
                    1,
                )?;
                if !self.call_ids.insert(id.clone()) {
                    return Err(self.tool_error("Google Interactions reused a function call ID"));
                }
                let output = self.tool_delta(id.clone(), Some(name), String::new());
                (
                    ActiveStep::FunctionCall {
                        id,
                        initial_arguments,
                        arguments: String::new(),
                        signature,
                    },
                    Some(output),
                )
            }
            _ => return Ok(None),
        };
        self.active_steps.insert(index, active);
        Ok(output)
    }

    fn step_delta(
        &mut self,
        index: Option<usize>,
        delta: InteractionsWireDelta,
    ) -> Result<Option<CompletionStreamEvent>, ProviderError> {
        let Some(active) = index.and_then(|index| self.active_steps.get_mut(&index)) else {
            if delta.delta_type == "arguments_delta" {
                return Err(self.tool_error(
                    "Google Interactions sent arguments for a function step that was not open",
                ));
            }
            return Ok(None);
        };
        let provider_id = self.provider_id;
        let model = self.model;
        let output = match (delta.delta_type.as_str(), active) {
            (kind @ ("text" | "image" | "audio"), ActiveStep::ModelOutput { spans }) => {
                let text = if kind == "text" {
                    delta.text
                } else {
                    let content = delta.content.unwrap_or_default();
                    media_delta(
                        kind,
                        delta.mime_type.or(content.mime_type),
                        delta.data.or(content.data),
                        delta.uri.or(content.uri),
                        provider_id.as_ref(),
                    )?
                };
                let Some(delta) = text.filter(|text| !text.is_empty()) else {
                    return Ok(None);
                };
                spans.record(
                    &mut self.text_offset,
                    delta.len(),
                    &mut self.budget,
                    provider_id.as_ref(),
                )?;
                Some(CompletionStreamEvent::TextDelta {
                    provider_id: provider_id.clone(),
                    model: model.clone(),
                    delta,
                })
            }
            ("thought_summary", ActiveStep::Thought { spans, .. }) if !self.omit_summaries => {
                let text = delta
                    .content
                    .filter(|content| {
                        content
                            .content_type
                            .as_deref()
                            .is_none_or(|kind| kind == "text")
                    })
                    .and_then(|content| content.text)
                    .or(delta.text);
                let Some(delta) = text.filter(|text| !text.is_empty()) else {
                    return Ok(None);
                };
                spans.record(
                    &mut self.thought_offset,
                    delta.len(),
                    &mut self.budget,
                    provider_id.as_ref(),
                )?;
                Some(CompletionStreamEvent::ThinkingDelta {
                    provider_id: provider_id.clone(),
                    model: model.clone(),
                    delta,
                })
            }
            ("thought_signature", ActiveStep::Thought { signature, .. })
            | ("thought_signature", ActiveStep::FunctionCall { signature, .. }) => {
                if let Some(chunk) = delta.signature {
                    self.budget
                        .charge(chunk.len(), 0)
                        .map_err(|error| utils::json_stream_error(provider_id.as_ref(), error))?;
                    signature.push_str(&chunk);
                }
                None
            }
            (
                "arguments_delta",
                ActiveStep::FunctionCall {
                    id,
                    initial_arguments,
                    arguments,
                    ..
                },
            ) => {
                let Some(mut fragment) = argument_text(delta.arguments)
                    .or(delta.arguments_delta)
                    .filter(|s| !s.is_empty())
                else {
                    return Ok(None);
                };
                self.budget
                    .charge(fragment.len(), 0)
                    .map_err(|error| utils::json_stream_error(provider_id.as_ref(), error))?;
                // A partial textual start value can precede the argument deltas.
                if arguments.is_empty()
                    && !initial_arguments.is_empty()
                    && serde_json::from_str::<Map<String, Value>>(initial_arguments).is_err()
                {
                    let mut prefix = std::mem::take(initial_arguments);
                    prefix.push_str(&fragment);
                    fragment = prefix;
                }
                arguments.push_str(&fragment);
                Some(CompletionStreamEvent::ToolCallDelta {
                    provider_id: provider_id.clone(),
                    model: model.clone(),
                    stream_key: id.clone(),
                    id: None,
                    name: None,
                    arguments_delta: fragment,
                })
            }
            ("arguments_delta", _) => {
                return Err(
                    self.tool_error("Google Interactions sent arguments for a non-function step")
                );
            }
            _ => None,
        };
        Ok(output)
    }

    fn stop_step(&mut self, index: usize) -> Result<Option<CompletionStreamEvent>, ProviderError> {
        let Some(step) = self.active_steps.remove(&index) else {
            return Ok(None);
        };
        let (replay, output) = match step {
            ActiveStep::Thought { signature, spans } => {
                let signature = (!signature.trim().is_empty()).then_some(signature);
                (ReplayStep::Thought { signature, spans }, None)
            }
            ActiveStep::ModelOutput { spans } => (ReplayStep::ModelOutput { spans }, None),
            ActiveStep::FunctionCall {
                id,
                initial_arguments,
                arguments,
                signature,
            } => {
                let streamed = !arguments.is_empty();
                let arguments = if streamed {
                    arguments
                } else if !initial_arguments.trim().is_empty() {
                    initial_arguments
                } else {
                    "{}".to_owned()
                };
                serde_json::from_str::<Map<String, Value>>(&arguments).map_err(|error| {
                    self.tool_error(format!("Google Interactions function step {index} has invalid JSON arguments: {error}"))
                })?;
                let signature = (!signature.trim().is_empty()).then_some(signature);
                if let Some(signature) = &signature {
                    self.thought_signatures
                        .insert(id.clone(), Value::String(signature.clone()));
                }
                let output = (!streamed).then(|| self.tool_delta(id.clone(), None, arguments));
                (ReplayStep::FunctionCall { id, signature }, output)
            }
        };
        self.replay_steps.insert(index, replay);
        Ok(output)
    }

    fn observe_interaction(
        &mut self,
        event: InteractionsSseEvent,
        is_complete: bool,
    ) -> Result<Option<String>, ProviderError> {
        let interaction = event.interaction.unwrap_or_default();
        if let Some(id) = utils::normalize_optional_text(interaction.id.or(event.interaction_id)) {
            self.response_id = Some(id);
        }
        self.update_usage(event.usage);
        self.update_usage(interaction.usage);
        let status = utils::normalize_optional_text(interaction.status.or(event.status))
            .map(|status| status.to_ascii_lowercase());
        let continuation_token = interaction.continuation_token.or(event.continuation_token);
        if status.as_deref() == Some("requires_continuation")
            || (is_complete
                && status.as_deref() == Some("incomplete")
                && continuation_token.is_some_and(|token| !token.trim().is_empty()))
        {
            return Err(ProviderError::classified(
                self.provider_id.as_ref(),
                ProviderErrorKind::Unavailable,
                "Google Interactions requires continuation to finish this long decode. This stateless route cannot resume it.",
                false,
            ));
        }
        Ok(status)
    }

    fn update_usage(&mut self, update: Option<GeminiInteractionsUsage>) {
        let Some(mut update) = update else { return };
        if let Some(prior) = self.usage.take() {
            update.total_input_tokens = update.total_input_tokens.or(prior.total_input_tokens);
            update.total_cached_tokens = update.total_cached_tokens.or(prior.total_cached_tokens);
            update.total_output_tokens = update.total_output_tokens.or(prior.total_output_tokens);
            update.total_thought_tokens =
                update.total_thought_tokens.or(prior.total_thought_tokens);
            update.total_tokens = update.total_tokens.or(prior.total_tokens);
            update.total_tool_use_tokens =
                update.total_tool_use_tokens.or(prior.total_tool_use_tokens);
        }
        self.usage = Some(update);
    }

    fn finish(mut self, status: &str) -> Result<CompletionStreamEvent, ProviderError> {
        if let Some(index) = self
            .active_steps
            .iter()
            .filter_map(|(index, step)| {
                matches!(step, ActiveStep::FunctionCall { .. }).then_some(index)
            })
            .min()
        {
            return Err(self.tool_error(format!(
                "Google Interactions ended with unclosed function step {index}"
            )));
        }
        let finish_reason = gemini_interactions_finish_reason(status).ok_or_else(|| {
            ProviderError::classified(
                self.provider_id.as_ref(),
                ProviderErrorKind::MalformedResponse,
                format!("Google interaction ended with status `{status}`"),
                false,
            )
        })?;
        if finish_reason == CompletionFinishReason::ToolCalls && self.call_ids.is_empty() {
            return Err(self.tool_error(
                "Google Interactions requires action without a completed function step",
            ));
        }

        for (index, active) in std::mem::take(&mut self.active_steps) {
            let step = match active {
                ActiveStep::Thought { signature, spans } => ReplayStep::Thought {
                    signature: (!signature.trim().is_empty()).then_some(signature),
                    spans,
                },
                ActiveStep::ModelOutput { spans } => ReplayStep::ModelOutput { spans },
                ActiveStep::FunctionCall { .. } => unreachable!("checked for open function steps"),
            };
            self.replay_steps.insert(index, step);
        }
        if self.replay_steps.values().any(|step| {
            matches!(
                step,
                ReplayStep::Thought {
                    signature: Some(_),
                    ..
                } | ReplayStep::FunctionCall {
                    signature: Some(_),
                    ..
                }
            )
        }) {
            let replay = self.replay_steps.into_values().collect::<Vec<_>>();
            self.thought_signatures.insert(
                REPLAY_STEPS_KEY.into(),
                Value::String(serde_json::to_string(&replay)?),
            );
        }
        let mut metadata = Map::new();
        if !self.thought_signatures.is_empty() {
            metadata.insert(
                "gemini_thought_signatures".to_owned(),
                Value::Object(self.thought_signatures),
            );
        }
        if let Some(id) = self.response_id {
            metadata.insert("interaction_id".to_owned(), Value::String(id));
        }
        Ok(CompletionStreamEvent::Completed {
            provider_id: self.provider_id.clone(),
            model: self.model.clone(),
            finish_reason: CompletionFinishReason::normalize_with_tool_calls(
                Some(finish_reason),
                !self.call_ids.is_empty(),
            ),
            usage: self.usage.map(gemini_interactions_usage_to_completion),
            provider_metadata: (!metadata.is_empty()).then_some(Value::Object(metadata)),
            end_turn: None,
        })
    }

    fn tool_delta(
        &self,
        id: String,
        name: Option<String>,
        arguments_delta: String,
    ) -> CompletionStreamEvent {
        CompletionStreamEvent::ToolCallDelta {
            provider_id: self.provider_id.clone(),
            model: self.model.clone(),
            id: name.as_ref().map(|_| id.clone()),
            stream_key: id,
            name,
            arguments_delta,
        }
    }

    fn tool_error(&self, message: impl Into<String>) -> ProviderError {
        ProviderError::classified(
            self.provider_id.as_ref(),
            ProviderErrorKind::ToolProtocolViolation,
            message,
            false,
        )
    }

    fn charge(&mut self, bytes: usize, items: usize) -> Result<(), ProviderError> {
        self.budget
            .charge(bytes, items)
            .map_err(|error| utils::json_stream_error(self.provider_id.as_ref(), error))
    }
}

enum ActiveStep {
    Thought {
        signature: String,
        spans: TranscriptSpans,
    },
    ModelOutput {
        spans: TranscriptSpans,
    },
    FunctionCall {
        id: String,
        initial_arguments: String,
        arguments: String,
        signature: String,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum ReplayStep {
    Thought {
        #[serde(skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
        spans: TranscriptSpans,
    },
    ModelOutput {
        spans: TranscriptSpans,
    },
    FunctionCall {
        id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
}

#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
struct TranscriptSpans(Vec<Range<usize>>);

impl TranscriptSpans {
    fn record(
        &mut self,
        offset: &mut usize,
        len: usize,
        budget: &mut StreamAccumulatorBudget,
        provider: &str,
    ) -> Result<(), ProviderError> {
        let end = offset.saturating_add(len);
        if let Some(last) = self.0.last_mut()
            && last.end == *offset
        {
            last.end = end;
        } else {
            budget
                .charge(size_of::<Range<usize>>(), 0)
                .map_err(|error| utils::json_stream_error(provider, error))?;
            self.0.push(*offset..end);
        }
        *offset = end;
        Ok(())
    }

    fn replay(self, transcript: &str, used: &mut usize) -> Option<String> {
        let mut text = String::new();
        for span in self.0 {
            let delta = transcript.get(span)?;
            *used = used.checked_add(delta.len())?;
            text.push_str(delta);
        }
        Some(text)
    }
}

#[derive(Debug, Deserialize)]
struct InteractionsSseEvent {
    #[serde(alias = "type")]
    event_type: Option<String>,
    #[serde(alias = "step_index")]
    index: Option<usize>,
    #[serde(alias = "content")]
    step: Option<InteractionsWireStepStart>,
    delta: Option<InteractionsWireDelta>,
    interaction: Option<InteractionsWireInteraction>,
    interaction_id: Option<String>,
    status: Option<String>,
    usage: Option<GeminiInteractionsUsage>,
    continuation_token: Option<String>,
    error: Option<GoogleRpcError>,
    #[serde(alias = "error_code")]
    code: Option<GoogleRpcCode>,
    message: Option<String>,
}

impl InteractionsSseEvent {
    fn take_error(&mut self, event_type: &str) -> Option<GoogleRpcError> {
        let error = self.error.take().or_else(|| {
            let interaction = self.interaction.as_mut()?;
            interaction.error.take().or_else(|| {
                let status = interaction.status.as_deref()?;
                if !status.eq_ignore_ascii_case("failed") {
                    return None;
                }
                interaction.errors.take()?.into_iter().next()
            })
        });
        if error.is_none()
            && self.code.is_none()
            && !matches!(event_type, "error" | "interaction.failed")
        {
            return None;
        }
        let mut error = error.unwrap_or_default();
        error.code = error.code.or_else(|| self.code.take());
        error.message = error.message.or_else(|| self.message.take());
        Some(error)
    }
}

#[derive(Debug, Deserialize)]
struct InteractionsWireStepStart {
    #[serde(rename = "type", default)]
    step_type: String,
    id: Option<String>,
    name: Option<String>,
    arguments: Option<Value>,
    signature: Option<String>,
}

#[derive(Debug, Deserialize)]
struct InteractionsWireDelta {
    #[serde(rename = "type", default)]
    delta_type: String,
    text: Option<String>,
    content: Option<InteractionsWireDeltaContent>,
    signature: Option<String>,
    arguments: Option<Value>,
    arguments_delta: Option<String>,
    data: Option<String>,
    mime_type: Option<String>,
    uri: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct InteractionsWireDeltaContent {
    #[serde(rename = "type")]
    content_type: Option<String>,
    text: Option<String>,
    data: Option<String>,
    mime_type: Option<String>,
    uri: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
struct InteractionsWireInteraction {
    id: Option<String>,
    status: Option<String>,
    usage: Option<GeminiInteractionsUsage>,
    continuation_token: Option<String>,
    error: Option<GoogleRpcError>,
    errors: Option<Vec<GoogleRpcError>>,
}

fn argument_text(arguments: Option<Value>) -> Option<String> {
    arguments.and_then(|value| match value {
        Value::Null => None,
        Value::String(text) => Some(text),
        other => Some(other.to_string()),
    })
}

fn media_delta(
    kind: &str,
    mime_type: Option<String>,
    data: Option<String>,
    uri: Option<String>,
    provider: &str,
) -> Result<Option<String>, ProviderError> {
    let mime = mime_type.as_deref().unwrap_or(if kind == "image" {
        "image/png"
    } else {
        "audio/wav"
    });
    let label = media_markdown_label(mime);
    if let Some(data) = data.filter(|data| !data.is_empty()) {
        if !valid_media_mime(mime) || !valid_inline_media_data(&data) {
            return Err(ProviderError::classified(
                provider,
                ProviderErrorKind::MalformedResponse,
                "Google Interactions sent an invalid media delta",
                false,
            ));
        }
        return Ok(Some(format!("\n{label}(data:{mime};base64,{data})\n")));
    }
    if let Some(uri) = uri {
        if !valid_file_uri(&uri) {
            return Err(ProviderError::classified(
                provider,
                ProviderErrorKind::MalformedResponse,
                "Google Interactions sent an invalid output media URI",
                false,
            ));
        }
        return Ok(Some(format!("\n{label}(<{uri}>)\n")));
    }
    Ok(None)
}

#[derive(Debug, Serialize)]
struct InteractionsRequest {
    model: String,
    store: bool,
    stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    system_instruction: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tools: Vec<GeminiInteractionsTool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    generation_config: Option<GeminiInteractionsGenerationConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_format: Option<InteractionsResponseFormat>,
    input: Vec<InteractionsStep>,
}

#[derive(Debug, Serialize)]
struct InteractionsResponseFormat {
    #[serde(rename = "type")]
    format_type: &'static str,
    mime_type: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    schema: Option<Value>,
}

impl From<&ResponseFormat> for InteractionsResponseFormat {
    fn from(format: &ResponseFormat) -> Self {
        let (mime_type, schema) = match format {
            ResponseFormat::Text => ("text/plain", None),
            ResponseFormat::JsonObject => (
                "application/json",
                Some(serde_json::json!({ "type": "object" })),
            ),
            ResponseFormat::JsonSchema { schema, .. } => ("application/json", Some(schema.clone())),
        };
        Self {
            format_type: "text",
            mime_type,
            schema,
        }
    }
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum InteractionsStep {
    UserInput {
        content: Vec<InteractionsContent>,
    },
    Thought {
        #[serde(skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        summary: Option<Vec<InteractionsContent>>,
    },
    ModelOutput {
        content: Vec<InteractionsContent>,
    },
    FunctionCall {
        id: String,
        name: String,
        arguments: Value,
        #[serde(skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    FunctionResult {
        call_id: String,
        name: String,
        result: InteractionsFunctionResult,
        #[serde(skip_serializing_if = "std::ops::Not::not")]
        is_error: bool,
    },
}

#[derive(Debug, Serialize)]
#[serde(untagged)]
enum InteractionsFunctionResult {
    Text(String),
    Parts(Vec<InteractionsContent>),
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum InteractionsContent {
    Text { text: String },
    Image { mime_type: String, data: String },
    Audio { mime_type: String, data: String },
    Video { mime_type: String, data: String },
    Document { mime_type: String, data: String },
}

fn push_user_steps(
    run: &CompletionInputRun,
    steps: &mut Vec<InteractionsStep>,
) -> Result<(), ProviderError> {
    let mut content = Vec::new();
    for part in wire_message::project(run) {
        match part {
            wire_message::WirePart::Text { text }
            | wire_message::WirePart::SystemMessage { text }
            | wire_message::WirePart::Reasoning { text } => {
                if !text.is_empty() {
                    content.push(InteractionsContent::Text { text });
                }
            }
            wire_message::WirePart::Attachment { item } => {
                content.push(attachment_content(&item)?);
            }
            wire_message::WirePart::ToolResult {
                tool_call_id,
                function,
                status,
                output_json,
                attachments,
                ..
            } => {
                flush_user_content(steps, &mut content);
                steps.push(build_function_result_step(
                    tool_call_id,
                    function.function_name(),
                    status,
                    output_json,
                    &attachments,
                )?);
            }
            wire_message::WirePart::ToolCall { .. } => {}
        }
    }
    flush_user_content(steps, &mut content);
    Ok(())
}

fn push_assistant_steps(
    run: &CompletionInputRun,
    steps: &mut Vec<InteractionsStep>,
) -> Result<(), ProviderError> {
    let projected = wire_message::project(run);
    let signatures = &run.provider_state.gemini_thought_signatures;
    if let Some(replayed) = replay_assistant_steps(signatures, &projected) {
        steps.extend(replayed);
    } else {
        push_legacy_assistant_steps(signatures, &projected, steps)?;
    }
    push_tool_steps(projected, steps)
}

fn replay_assistant_steps(
    signatures: &BTreeMap<String, String>,
    projected: &[wire_message::WirePart],
) -> Option<Vec<InteractionsStep>> {
    let layout: Vec<ReplayStep> = serde_json::from_str(signatures.get(REPLAY_STEPS_KEY)?).ok()?;
    let mut text = String::new();
    let mut thoughts = String::new();
    let mut calls = HashMap::new();
    for part in projected {
        match part {
            wire_message::WirePart::Text { text: delta } => text.push_str(delta),
            wire_message::WirePart::Reasoning { text } => thoughts.push_str(text),
            wire_message::WirePart::ToolCall {
                id,
                function,
                arguments_json,
            } => {
                calls.insert(id.as_str(), (function.function_name(), arguments_json));
            }
            wire_message::WirePart::ToolResult { .. } => {}
            _ => return None,
        }
    }
    let (mut used_text, mut used_thoughts) = (0, 0);
    let mut steps = Vec::new();
    for part in layout {
        match part {
            ReplayStep::Thought { signature, spans } => {
                let text = spans.replay(&thoughts, &mut used_thoughts)?;
                if signature.is_some() || !text.is_empty() {
                    steps.push(InteractionsStep::Thought {
                        signature,
                        summary: summary_content(text),
                    });
                }
            }
            ReplayStep::ModelOutput { spans } => {
                let delta = spans.replay(&text, &mut used_text)?;
                if !delta.is_empty() {
                    steps.push(InteractionsStep::ModelOutput {
                        content: vec![InteractionsContent::Text { text: delta }],
                    });
                }
            }
            ReplayStep::FunctionCall { id, signature } => {
                let (name, args) = calls.remove(id.as_str())?;
                let signature = signature.or_else(|| {
                    signatures
                        .get(id.as_str())
                        .filter(|value| !value.trim().is_empty())
                        .cloned()
                });
                steps.push(InteractionsStep::FunctionCall {
                    id,
                    name: name.to_owned(),
                    arguments: parse_json_or_object(args),
                    signature,
                });
            }
        }
    }
    (used_text == text.len() && used_thoughts == thoughts.len() && calls.is_empty())
        .then_some(steps)
}

fn push_legacy_assistant_steps(
    signatures: &BTreeMap<String, String>,
    projected: &[wire_message::WirePart],
    steps: &mut Vec<InteractionsStep>,
) -> Result<(), ProviderError> {
    let final_signature = signatures
        .get(GEMINI_FINAL_PART_SIGNATURE_KEY)
        .filter(|value| !value.trim().is_empty());
    let has_tool_calls = projected
        .iter()
        .any(|part| matches!(part, wire_message::WirePart::ToolCall { .. }));
    let mut reasoning = String::new();
    let mut has_signed_step = false;
    for part in projected {
        match part {
            wire_message::WirePart::Reasoning { text } => {
                reasoning.push_str(text);
            }
            wire_message::WirePart::Text { text }
            | wire_message::WirePart::SystemMessage { text } => {
                if !has_tool_calls {
                    let signature = final_signature
                        .filter(|_| !has_signed_step)
                        .map(String::as_str);
                    if signature.is_some() {
                        has_signed_step = true;
                    }
                    push_thought(steps, signature, std::mem::take(&mut reasoning));
                }
                if !text.is_empty() {
                    push_model_output(steps, InteractionsContent::Text { text: text.clone() });
                }
            }
            wire_message::WirePart::Attachment { item } => {
                push_model_output(steps, attachment_content(item)?);
            }
            wire_message::WirePart::ToolCall {
                id,
                function,
                arguments_json,
            } => {
                if !reasoning.trim().is_empty() {
                    push_thought(steps, None, std::mem::take(&mut reasoning));
                }
                let explicit = signatures
                    .get(id)
                    .filter(|value| !value.trim().is_empty())
                    .cloned()
                    .or_else(|| {
                        (!has_signed_step)
                            .then(|| final_signature.cloned())
                            .flatten()
                    });
                let signature = match explicit {
                    Some(signature) => {
                        has_signed_step = true;
                        Some(signature)
                    }
                    None if !has_signed_step => Some(GEMINI_SKIP_THOUGHT_SIGNATURE.to_owned()),
                    None => None,
                };
                steps.push(InteractionsStep::FunctionCall {
                    id: id.clone(),
                    name: function.function_name().to_owned(),
                    arguments: parse_json_or_object(arguments_json),
                    signature,
                });
            }
            wire_message::WirePart::ToolResult { .. } => {}
        }
    }
    let signature = final_signature
        .filter(|_| !has_signed_step)
        .map(String::as_str);
    if signature.is_some() || !reasoning.is_empty() {
        push_thought(steps, signature, reasoning);
    }
    Ok(())
}

fn push_tool_steps(
    projected: Vec<wire_message::WirePart>,
    steps: &mut Vec<InteractionsStep>,
) -> Result<(), ProviderError> {
    for part in projected {
        if let wire_message::WirePart::ToolResult {
            tool_call_id,
            function,
            status,
            output_json,
            attachments,
            ..
        } = part
        {
            steps.push(build_function_result_step(
                tool_call_id,
                function.function_name(),
                status,
                output_json,
                &attachments,
            )?);
        }
    }
    Ok(())
}

fn build_function_result_step(
    call_id: String,
    function_name: &str,
    status: CompletionInputToolResultStatus,
    output_json: String,
    attachments: &[AttachmentItem],
) -> Result<InteractionsStep, ProviderError> {
    let name = if function_name.trim().is_empty() {
        "tool_result"
    } else {
        function_name.trim()
    };
    let mut content = Vec::new();
    if !output_json.is_empty() {
        content.push(InteractionsContent::Text { text: output_json });
    }
    for item in attachments {
        let part = attachment_content(item)?;
        match (content.last_mut(), part) {
            (
                Some(InteractionsContent::Text { text }),
                InteractionsContent::Text { text: next },
            ) => {
                text.push('\n');
                text.push_str(&next);
            }
            (_, part) => content.push(part),
        }
    }
    let result = match content.as_mut_slice() {
        [] => InteractionsFunctionResult::Text(String::new()),
        [InteractionsContent::Text { text }] => {
            InteractionsFunctionResult::Text(std::mem::take(text))
        }
        _ => InteractionsFunctionResult::Parts(content),
    };
    Ok(InteractionsStep::FunctionResult {
        call_id,
        name: name.to_owned(),
        result,
        is_error: status != CompletionInputToolResultStatus::Completed,
    })
}

fn needs_text_projection(item: &AttachmentItem) -> bool {
    item.kind == AttachmentKind::File
        && wire_message::normalized_mime(&item.mime) != "text/csv"
        && !matches!(
            item.source,
            AttachmentSource::LocalPath { .. } | AttachmentSource::Unavailable { .. }
        )
}

fn validate_text_attachment(item: &AttachmentItem) -> Result<String, ProviderError> {
    wire_message::attachment_text(item).ok_or_else(|| {
        ProviderError::Config(
            "Google Interactions text attachments require valid UTF-8 content".to_owned(),
        )
    })
}

fn attachment_content(item: &AttachmentItem) -> Result<InteractionsContent, ProviderError> {
    media_input::validate(MediaProtocol::Gemini, std::slice::from_ref(item))?;
    if matches!(
        item.source,
        AttachmentSource::LocalPath { .. } | AttachmentSource::Unavailable { .. }
    ) {
        return Ok(InteractionsContent::Text {
            text: wire_message::hint_text(item),
        });
    }
    if needs_text_projection(item) {
        return Ok(InteractionsContent::Text {
            text: validate_text_attachment(item)?,
        });
    }
    let (mime_type, data) = wire_message::base64_with_mime(item).ok_or_else(|| {
        ProviderError::Config("Google Interactions media requires inline data".to_owned())
    })?;
    Ok(match item.kind {
        AttachmentKind::Image => InteractionsContent::Image { mime_type, data },
        AttachmentKind::Audio => {
            let mime_type = match mime_type.as_str() {
                "audio/x-wav" => "audio/wav".to_owned(),
                "audio/x-flac" => "audio/flac".to_owned(),
                "audio/mp4" => "audio/m4a".to_owned(),
                _ => mime_type,
            };
            InteractionsContent::Audio { mime_type, data }
        }
        AttachmentKind::Video => InteractionsContent::Video { mime_type, data },
        AttachmentKind::Pdf | AttachmentKind::File => {
            InteractionsContent::Document { mime_type, data }
        }
    })
}

fn flush_user_content(steps: &mut Vec<InteractionsStep>, content: &mut Vec<InteractionsContent>) {
    if content.is_empty() {
        return;
    }
    if let Some(InteractionsStep::UserInput { content: previous }) = steps.last_mut() {
        previous.append(content);
    } else {
        steps.push(InteractionsStep::UserInput {
            content: std::mem::take(content),
        });
    }
}

fn push_model_output(steps: &mut Vec<InteractionsStep>, next: InteractionsContent) {
    if let Some(InteractionsStep::ModelOutput { content }) = steps.last_mut() {
        match (content.last_mut(), next) {
            (
                Some(InteractionsContent::Text { text }),
                InteractionsContent::Text { text: next },
            ) => text.push_str(&next),
            (_, next) => content.push(next),
        }
    } else {
        steps.push(InteractionsStep::ModelOutput {
            content: vec![next],
        });
    }
}

fn push_thought(steps: &mut Vec<InteractionsStep>, signature: Option<&str>, reasoning: String) {
    let summary = summary_content(reasoning);
    if signature.is_some() || summary.is_some() {
        steps.push(InteractionsStep::Thought {
            signature: signature.map(str::to_owned),
            summary,
        });
    }
}

fn summary_content(text: String) -> Option<Vec<InteractionsContent>> {
    (!text.is_empty()).then(|| vec![InteractionsContent::Text { text }])
}

fn parse_json_or_object(raw: &str) -> Value {
    Value::Object(serde_json::from_str::<Map<String, Value>>(raw).unwrap_or_default())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::gemini::protocol::spawn_mock_server;
    use agena_domain::{CapabilitySupport, ReasoningEffort, ThinkingRequest, ToolApiFunction};
    use agena_provider::{
        CompletionInputPart, CompletionInputProviderState, CompletionToolCall, ModelToolFunction,
        ProviderErrorKind,
    };

    fn base_request(model: &str) -> CompletionRequest {
        CompletionRequest {
            model: ModelId::new(model),
            system: Some("Be concise.".to_owned()),
            turns: vec![CompletionInputRun {
                role: Role::User,
                parts: vec![CompletionInputPart::Text {
                    text: "Hello".to_owned(),
                }],
                provider_state: Default::default(),
            }],
            tool_api_functions: Vec::new(),
            provider_native_tools: Default::default(),
            disable_tools: false,
            temperature: None,
            max_output_tokens: Some(1024),
            prompt_cache_key: None,
            previous_response_id: None,
            prompt_window_generation: None,
            provider_compaction: None,
            stop_sequences: Vec::new(),
            top_p: None,
            top_k: None,
            seed: None,
            thinking: Some(ThinkingRequest::Effort {
                effort: ReasoningEffort::High,
            }),
            verbosity: None,
            model_supports_parallel_tool_calls: None,
            response_format: None,
            responses_api_metadata: None,
            request_override: Default::default(),
        }
    }

    #[tokio::test]
    async fn streams_thinking_text_tool_call_thought_signature_and_usage() {
        let sse_body = concat!(
            "data: {\"event_type\":\"interaction.start\",\"interaction\":{\"id\":\"int_1\"}}\n\n",
            "data: {\"event_type\":\"step.start\",\"index\":0,\"step\":{\"type\":\"thought\"}}\n\n",
            "data: {\"event_type\":\"step.delta\",\"index\":0,\"delta\":{\"type\":\"thought_summary\",\"content\":{\"type\":\"text\",\"text\":\"Checking files\"}}}\n\n",
            "data: {\"event_type\":\"step.delta\",\"index\":0,\"delta\":{\"type\":\"thought_signature\",\"signature\":\"sig-part-1\"}}\n\n",
            "data: {\"event_type\":\"step.delta\",\"index\":0,\"delta\":{\"type\":\"thought_signature\",\"signature\":\"-part-2\"}}\n\n",
            "data: {\"event_type\":\"step.stop\",\"index\":0}\n\n",
            "data: {\"event_type\":\"step.start\",\"index\":1,\"step\":{\"type\":\"model_output\"}}\n\n",
            "data: {\"event_type\":\"step.delta\",\"index\":1,\"delta\":{\"type\":\"text\",\"text\":\"Let me inspect.\"}}\n\n",
            "data: {\"event_type\":\"step.stop\",\"index\":1}\n\n",
            "data: {\"event_type\":\"step.start\",\"index\":2,\"step\":{\"type\":\"function_call\",\"id\":\"call_1\",\"name\":\"tools_call\",\"signature\":\"sig-call-1\"}}\n\n",
            "data: {\"event_type\":\"step.delta\",\"index\":2,\"delta\":{\"type\":\"arguments_delta\",\"arguments\":\"{\\\"tool\\\":\"}}\n\n",
            "data: {\"event_type\":\"step.delta\",\"index\":2,\"delta\":{\"type\":\"arguments_delta\",\"arguments\":\"\\\"fs.read\\\"}\"}}\n\n",
            "data: {\"event_type\":\"step.delta\",\"index\":2,\"delta\":{\"type\":\"thought_signature\",\"signature\":\"-2\"}}\n\n",
            "data: {\"event_type\":\"step.stop\",\"index\":2}\n\n",
            "data: {\"event_type\":\"interaction.completed\",\"interaction\":{\"id\":\"int_1\",\"status\":\"requires_action\",\"usage\":{\"total_input_tokens\":100,\"total_cached_tokens\":20,\"total_output_tokens\":30,\"total_thought_tokens\":40,\"total_tokens\":170}}}\n\n",
        );

        let (base_url, server) = spawn_mock_server(
            "HTTP/1.1 200 OK",
            "Content-Type: text/event-stream\r\n",
            sse_body,
        )
        .await;

        let adapter = GeminiInteractionsAdapter::new_managed_with_options(
            "gemini",
            reqwest::Client::new(),
            crate::test_support::api_key("AIza-test-key"),
            base_url,
            "gemini-4-hydrogen",
            GeminiInteractionsAdapterOptions::default(),
        );

        let response = adapter
            .complete(base_request("gemini-4-hydrogen"))
            .await
            .unwrap();
        let captured = server.await.unwrap();

        assert!(captured.starts_with("POST /interactions HTTP/1.1"));
        assert!(
            captured
                .to_ascii_lowercase()
                .contains("x-goog-api-key: aiza-test-key"),
            "captured request:\n{captured}"
        );
        assert!(captured.contains("\"store\":false"));
        assert!(captured.contains("\"thinking_level\":\"high\""));
        assert!(captured.contains("\"thinking_summaries\":\"auto\""));

        assert_eq!(response.text, "Let me inspect.");
        assert_eq!(response.reasoning_text.as_deref(), Some("Checking files"));
        assert_eq!(
            response.finish_reason,
            Some(CompletionFinishReason::ToolCalls)
        );
        assert_eq!(
            response.tool_calls,
            vec![CompletionToolCall::Function {
                id: "call_1".to_owned(),
                name: "tools_call".to_owned(),
                arguments_json: r#"{"tool":"fs.read"}"#.to_owned(),
            }]
        );
        let usage = response.usage.unwrap();
        assert_eq!(usage.input_tokens, 80);
        assert_eq!(usage.cache_read_tokens, 20);
        assert_eq!(usage.output_tokens, 30);
        assert_eq!(usage.reasoning_tokens, 40);
        let metadata = response.provider_metadata.as_ref().unwrap();
        assert_eq!(
            metadata
                .pointer("/gemini_thought_signatures/call_1")
                .and_then(Value::as_str),
            Some("sig-call-1-2")
        );
        // The thought signature stays on its own thought step, and the call
        // signature stays on the function_call step instead of being squashed
        // into a synthetic thought step.
        let replay = metadata["gemini_thought_signatures"]["$interactions_steps"]
            .as_str()
            .unwrap();
        assert!(replay.contains("sig-part-1-part-2"), "{replay}");
        assert!(replay.contains("sig-call-1-2"), "{replay}");

        let mut replay_request = base_request("gemini-4-hydrogen");
        replay_request.turns.push(CompletionInputRun {
            role: Role::Assistant,
            parts: vec![
                CompletionInputPart::Reasoning {
                    text: "Checking files".to_owned(),
                },
                CompletionInputPart::Text {
                    text: "Let me inspect.".to_owned(),
                },
                CompletionInputPart::ToolCall {
                    id: "call_1".to_owned(),
                    function: ModelToolFunction::from(ToolApiFunction::Call),
                    arguments_json: r#"{"tool":"fs.read"}"#.to_owned(),
                },
            ],
            provider_state: CompletionInputProviderState {
                gemini_thought_signatures: serde_json::from_value(
                    metadata["gemini_thought_signatures"].clone(),
                )
                .unwrap(),
                ..Default::default()
            },
        });
        let wire = GeminiInteractionsAdapter::build_interactions_request(&replay_request).unwrap();
        assert!(matches!(
            &wire.input[1],
            InteractionsStep::Thought {
                signature: Some(sig),
                summary: Some(_),
            } if sig == "sig-part-1-part-2"
        ));
        assert!(matches!(
            &wire.input[2],
            InteractionsStep::ModelOutput { content }
                if matches!(&content[..], [InteractionsContent::Text { text }] if text == "Let me inspect.")
        ));
        assert!(matches!(
            &wire.input[3],
            InteractionsStep::FunctionCall { id, signature: Some(sig), .. }
                if id == "call_1" && sig == "sig-call-1-2"
        ));
    }

    #[tokio::test]
    async fn lists_models_from_standard_models_endpoint() {
        let body = r#"{"models":[{"name":"models/gemini-4-hydrogen","displayName":"Gemini 4 Hydrogen","inputTokenLimit":1048576,"outputTokenLimit":65536}]}"#;
        let (base_url, server) = spawn_mock_server(
            "HTTP/1.1 200 OK",
            "Content-Type: application/json\r\n",
            body,
        )
        .await;

        let adapter = GeminiInteractionsAdapter::new_managed_with_options(
            "gemini",
            reqwest::Client::new(),
            crate::test_support::api_key("AIza-test-key"),
            base_url,
            "gemini-4-hydrogen",
            GeminiInteractionsAdapterOptions::default(),
        );

        let models = adapter.list_models().await.unwrap();
        let captured = server.await.unwrap();

        assert!(captured.starts_with("GET /models HTTP/1.1"));
        assert!(
            captured
                .to_ascii_lowercase()
                .contains("x-goog-api-key: aiza-test-key"),
            "captured request:\n{captured}"
        );
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id.as_ref(), "gemini-4-hydrogen");
        assert_eq!(models[0].display_name.as_deref(), Some("Gemini 4 Hydrogen"));
        assert_eq!(
            models[0].capabilities.audio_input,
            CapabilitySupport::Supported
        );
    }

    #[tokio::test]
    async fn respects_custom_auth_header_and_scheme() {
        let sse_body = concat!(
            "data: {\"event_type\":\"step.start\",\"index\":0,\"step\":{\"type\":\"model_output\"}}\n\n",
            "data: {\"event_type\":\"step.delta\",\"index\":0,\"delta\":{\"type\":\"text\",\"text\":\"ok\"}}\n\n",
            "data: {\"event_type\":\"step.stop\",\"index\":0}\n\n",
            "data: {\"event_type\":\"interaction.completed\",\"interaction\":{\"id\":\"int_2\",\"status\":\"completed\"}}\n\n",
        );
        let (base_url, server) = spawn_mock_server(
            "HTTP/1.1 200 OK",
            "Content-Type: text/event-stream\r\n",
            sse_body,
        )
        .await;

        let adapter = GeminiInteractionsAdapter::new_managed_with_options(
            "gemini",
            reqwest::Client::new(),
            crate::test_support::api_key("proxy-token"),
            base_url,
            "gemini-4-hydrogen",
            GeminiInteractionsAdapterOptions {
                auth_header: Some(("authorization".to_owned(), Some("Bearer".to_owned()))),
                ..Default::default()
            },
        );

        let response = adapter
            .complete(base_request("gemini-4-hydrogen"))
            .await
            .unwrap();
        let captured = server.await.unwrap();

        assert_eq!(response.text, "ok");
        assert!(
            captured
                .to_ascii_lowercase()
                .contains("authorization: bearer proxy-token"),
            "captured request:\n{captured}"
        );
    }

    #[test]
    fn replays_signed_thoughts_and_inserts_skip_sentinel_for_unsigned_tool_calls() {
        let mut request = base_request("gemini-4-hydrogen");
        let signed_turn = CompletionInputRun {
            role: Role::Assistant,
            parts: vec![
                CompletionInputPart::Reasoning {
                    text: "Plan".to_owned(),
                },
                CompletionInputPart::ToolCall {
                    id: "call_signed".to_owned(),
                    function: ModelToolFunction::from(ToolApiFunction::Call),
                    arguments_json: r#"{"tool":"fs.read"}"#.to_owned(),
                },
            ],
            provider_state: CompletionInputProviderState {
                gemini_thought_signatures: BTreeMap::from([(
                    "call_signed".to_owned(),
                    "sig-xyz".to_owned(),
                )]),
                ..Default::default()
            },
        };
        let unsigned_turn = CompletionInputRun {
            role: Role::Assistant,
            parts: vec![CompletionInputPart::ToolCall {
                id: "call_cross_model".to_owned(),
                function: ModelToolFunction::from(ToolApiFunction::Call),
                arguments_json: r#"{"tool":"fs.list"}"#.to_owned(),
            }],
            provider_state: Default::default(),
        };
        request.turns.push(signed_turn);
        request.turns.push(unsigned_turn);

        let wire = GeminiInteractionsAdapter::build_interactions_request(&request).unwrap();
        assert!(matches!(
            &wire.input[1],
            InteractionsStep::Thought {
                signature: None,
                summary: Some(_),
            }
        ));
        assert!(matches!(
            &wire.input[2],
            InteractionsStep::FunctionCall { id, signature: Some(sig), .. }
                if id == "call_signed" && sig == "sig-xyz"
        ));
        assert!(matches!(
            &wire.input[3],
            InteractionsStep::FunctionCall { id, signature: Some(sig), .. }
                if id == "call_cross_model" && sig == GEMINI_SKIP_THOUGHT_SIGNATURE
        ));
    }

    #[test]
    fn unsigned_legacy_tool_call_carries_skip_sentinel_on_function_call() {
        let mut request = base_request("gemini-4-hydrogen");
        request.turns.push(CompletionInputRun {
            role: Role::Assistant,
            parts: vec![CompletionInputPart::ToolCall {
                id: "call_unsigned".to_owned(),
                function: ModelToolFunction::from(ToolApiFunction::Call),
                arguments_json: r#"{"tool":"fs.list"}"#.to_owned(),
            }],
            provider_state: Default::default(),
        });
        let wire = GeminiInteractionsAdapter::build_interactions_request(&request).unwrap();
        assert!(matches!(
            &wire.input[1],
            InteractionsStep::FunctionCall { id, signature: Some(sig), .. }
                if id == "call_unsigned" && sig == GEMINI_SKIP_THOUGHT_SIGNATURE
        ));
    }

    #[test]
    fn generation_config_preserves_sampling_parameters() {
        let mut request = base_request("gemini-4-hydrogen");
        request.temperature = Some(0.25);
        request.top_p = Some(0.75);
        request.seed = Some(42);
        request.stop_sequences = vec!["STOP".to_owned()];
        let body = serde_json::to_value(
            GeminiInteractionsAdapter::build_interactions_request(&request).unwrap(),
        )
        .unwrap();
        assert_eq!(body["generation_config"]["temperature"], 0.25);
        assert_eq!(body["generation_config"]["top_p"], 0.75);
        assert_eq!(body["generation_config"]["seed"], 42);
        assert_eq!(
            body["generation_config"]["stop_sequences"],
            serde_json::json!(["STOP"])
        );
    }

    #[tokio::test]
    async fn daily_429_is_non_retryable_and_includes_hint() {
        let error_body = r#"{"error":{"code":429,"message":"You have reached today's Gemini 4 Hydrogen limit. Resets in 4 hours."}}"#;
        let (base_url, _server) = spawn_mock_server(
            "HTTP/1.1 429 Too Many Requests",
            "Content-Type: application/json\r\n",
            error_body,
        )
        .await;

        let adapter = GeminiInteractionsAdapter::new_managed_with_options(
            "gemini",
            reqwest::Client::new(),
            crate::test_support::api_key("AIza-test-key"),
            base_url,
            "gemini-4-hydrogen",
            GeminiInteractionsAdapterOptions::default(),
        );

        let err = adapter
            .complete(base_request("gemini-4-hydrogen"))
            .await
            .unwrap_err();
        assert!(!err.retryable());
        assert_eq!(
            err.provider_error_kind(),
            Some(ProviderErrorKind::QuotaExceeded)
        );
        assert!(err.to_string().contains("Daily limit reached"));
    }

    #[tokio::test]
    async fn premature_stream_eof_returns_error() {
        let sse_body = concat!(
            "data: {\"event_type\":\"step.start\",\"index\":0,\"step\":{\"type\":\"model_output\"}}\n\n",
            "data: {\"event_type\":\"step.delta\",\"index\":0,\"delta\":{\"type\":\"text\",\"text\":\"partial\"}}\n\n",
        );
        let (base_url, _server) = spawn_mock_server(
            "HTTP/1.1 200 OK",
            "Content-Type: text/event-stream\r\n",
            sse_body,
        )
        .await;

        let adapter = GeminiInteractionsAdapter::new_managed_with_options(
            "gemini",
            reqwest::Client::new(),
            crate::test_support::api_key("AIza-test-key"),
            base_url,
            "gemini-4-hydrogen",
            GeminiInteractionsAdapterOptions::default(),
        );

        let err = adapter
            .complete(base_request("gemini-4-hydrogen"))
            .await
            .unwrap_err();
        assert!(
            err.to_string()
                .contains("closed before a terminal response event")
        );
    }

    #[test]
    fn request_encodes_structured_format_and_media_in_user_and_tool_steps() {
        let mut request = base_request("gemini-3.8-flash");
        request.thinking = Some(ThinkingRequest::Adaptive {
            effort: Some(ReasoningEffort::Medium),
            display: Some(ThinkingDisplay::Omitted),
        });
        let schema = serde_json::json!({"type":"object","properties":{"answer":{"type":"string"}}});
        request.response_format = Some(ResponseFormat::JsonSchema {
            name: "output".into(),
            schema: schema.clone(),
            strict: Some(true),
        });
        let mut attachments = Vec::new();
        for (kind, mime) in [
            ("audio", "audio/wav"),
            ("video", "video/mp4"),
            ("pdf", "application/pdf"),
        ] {
            let attachment = serde_json::json!({
                "kind":kind,"mime":mime,"source":{"type":"base64","data":"YWJj"}
            });
            request.turns[0].parts.push(
                serde_json::from_value(serde_json::json!({
                    "type":"attachment", "attachment":attachment
                }))
                .unwrap(),
            );
            attachments.push(attachment);
        }
        request.turns.push(
            serde_json::from_value(serde_json::json!({
                "role":"tool","parts":[{
                    "type":"tool_result","tool_call_id":"media-call","function":"tools_call",
                    "output_json":"{}","attachments":attachments
                }]
            }))
            .unwrap(),
        );
        let adapter = GeminiInteractionsAdapter::new_managed_with_options(
            "gemini",
            reqwest::Client::new(),
            crate::test_support::api_key("managed-key"),
            "https://example.test/v1beta",
            "gemini-3.8-flash",
            Default::default(),
        );
        let items = wire_message::project(&request.turns[0])
            .into_iter()
            .filter_map(|part| match part {
                wire_message::WirePart::Attachment { item } => Some(item),
                _ => None,
            })
            .collect::<Vec<_>>();
        adapter
            .validate_media_inputs_for_adapter(None, &request.model, &items)
            .unwrap();
        let body = serde_json::to_value(
            GeminiInteractionsAdapter::build_interactions_request(&request).unwrap(),
        )
        .unwrap();
        assert_eq!(
            body["response_format"],
            serde_json::json!({
                "type":"text","mime_type":"application/json","schema":schema
            })
        );
        assert_eq!(body["generation_config"]["thinking_level"], "medium");
        assert_eq!(body["generation_config"]["thinking_summaries"], "none");
        let user = body["input"][0]["content"].as_array().unwrap();
        let result = body["input"][1]["result"].as_array().unwrap();
        for (index, (kind, mime)) in [
            ("audio", "audio/wav"),
            ("video", "video/mp4"),
            ("document", "application/pdf"),
        ]
        .into_iter()
        .enumerate()
        {
            let expected = serde_json::json!({"type":kind,"mime_type":mime,"data":"YWJj"});
            assert_eq!(user[index + 1], expected);
            assert_eq!(result[index + 1], expected);
        }
    }

    #[tokio::test]
    async fn interactions_stream_rejects_unclosed_and_invalid_function_arguments() {
        let start = serde_json::json!({"event_type":"step.start","index":0,"step":{
            "type":"function_call","id":"call_fixture","name":"tools_call"
        }});
        let terminal =
            serde_json::json!({"event_type":"interaction.completed","status":"requires_action"});
        for (events, detail) in [
            (
                vec![start.clone(), terminal.clone()],
                "unclosed function step",
            ),
            (
                vec![
                    start,
                    serde_json::json!({"event_type":"step.delta","index":0,"delta":{"type":"arguments_delta","arguments":"{\"tool\":"}}),
                    serde_json::json!({"event_type":"step.stop","index":0}),
                    terminal,
                ],
                "invalid JSON arguments",
            ),
        ] {
            let error = interactions_fixture_stream(events)
                .collect::<Vec<_>>()
                .await
                .into_iter()
                .collect::<Result<Vec<_>, _>>()
                .unwrap_err();
            assert_eq!(
                error.provider_error_kind(),
                Some(ProviderErrorKind::ToolProtocolViolation)
            );
            assert!(!error.retryable());
            assert!(error.to_string().contains(detail));
        }
    }

    #[tokio::test]
    async fn interactions_stream_reads_created_media_and_step_usage() {
        let events = vec![
            serde_json::json!({"event_type":"interaction.created","interaction":{"id":"int_media","status":"in_progress"}}),
            serde_json::json!({"event_type":"step.start","index":1,"step":{"type":"model_output"}}),
            serde_json::json!({"event_type":"step.delta","index":1,"delta":{"type":"image","data":"YWJj","mime_type":"image/png"}}),
            serde_json::json!({"event_type":"step.delta","index":1,"delta":{"type":"audio","data":"ZGVm","mime_type":"audio/wav"}}),
            serde_json::json!({"event_type":"step.stop","index":1,"usage":{"total_tool_use_tokens":13,"total_output_tokens":5}}),
            serde_json::json!({"event_type":"interaction.completed","status":"completed","usage":{"total_input_tokens":40}}),
        ];
        let result = utils::aggregate_stream(
            "gemini",
            ModelId::new("gemini-3.8-flash"),
            interactions_fixture_stream(events),
        )
        .await
        .unwrap();
        assert_eq!(
            result.provider_metadata.unwrap()["interaction_id"],
            "int_media"
        );
        assert_eq!(
            result.text,
            "\n![Generated image](data:image/png;base64,YWJj)\n\n[Generated audio](data:audio/wav;base64,ZGVm)\n"
        );
        let usage = result.usage.unwrap();
        assert_eq!(
            (
                usage.input_tokens,
                usage.output_tokens,
                usage.tool_use_tokens
            ),
            (40, 5, 13)
        );
    }

    #[tokio::test]
    async fn interactions_stream_preserves_rpc_code_and_reports_long_decode() {
        let mut events = interactions_fixture_stream(vec![
            serde_json::json!({"event_type":"error","error":{"code":"gateway_timeout","message":"gateway timed out"}}),
        ]);
        let error = events.next().await.unwrap().unwrap_err();
        assert_eq!(
            error.provider_error_kind(),
            Some(ProviderErrorKind::Timeout)
        );
        assert!(error.retryable());
        assert!(error.to_string().contains("gateway_timeout"));
        let mut events = interactions_fixture_stream(vec![
            serde_json::json!({"event_type":"interaction.status_update", "status":"requires_continuation","continuation_token":"opaque-token"}),
        ]);
        let error = events.next().await.unwrap().unwrap_err();
        assert_eq!(
            error.provider_error_kind(),
            Some(ProviderErrorKind::Unavailable)
        );
        assert!(!error.retryable());
        assert!(error.to_string().contains("requires continuation"));
        assert!(!error.to_string().contains("opaque-token"));
    }

    fn interactions_fixture_stream(events: Vec<Value>) -> InteractionsCompletionStream {
        project_interactions_stream(
            futures_util::stream::iter(events.into_iter().map(|event| {
                Ok(sse::SseEnvelope {
                    event: None,
                    id: None,
                    retry: None,
                    data: sse::JsonEventPayload::Event(serde_json::from_value(event).unwrap()),
                })
            })),
            ProviderId::new("gemini"),
            ModelId::new("gemini-3.8-flash"),
            false,
        )
    }
}
