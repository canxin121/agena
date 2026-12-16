use super::RESPONSES_ADAPTER_KIND;
use super::openai_response_types::apply_chat_prompt_cache_hints;
use super::openai_setup::OpenAiEndpoint;
use super::openai_wire::openai_chat_tool_name;
use super::{
    AttachmentItem, AttachmentKind, AttachmentSource, BTreeMap, CompletionRequest, Deserialize,
    HashMap, ModelId, OpenAiFunctionCallItem, OpenAiFunctionCallOutputItem, OpenAiInputContent,
    OpenAiInputMessage, OpenAiListedModel, OpenAiProfile, OpenAiResponsesBackend,
    OpenAiResponsesInputItem, OpenAiResponsesReasoningConfig, OpenAiResponsesRequest,
    OpenAiResponsesTextConfig, OpenAiResponsesTextFormat, OpenAiTransport, ProviderError,
    ProviderId, RequestHeaderContext, Role, chat_wire, responses_input_call_id, session_text_lossy,
    utils, validate_responses_input, wire_message,
};
use agena_domain::Model;
use agena_provider::{
    CompletionInputAttachment, CompletionInputAttachmentKind, CompletionInputAttachmentSource,
    CompletionInputPart, CompletionInputRun, PromptCacheMode, ProviderCompactionContext,
};
use std::collections::HashSet;

pub(super) const COMPACTION_USAGE_ITEM: &str = "agena.openai_responses_compaction_usage";

impl OpenAiTransport {
    pub(super) fn is_vision_request(request: &CompletionRequest) -> bool {
        let is_image = |attachment: &CompletionInputAttachment| {
            attachment.kind == CompletionInputAttachmentKind::Image
                && !matches!(
                    attachment.source,
                    CompletionInputAttachmentSource::Unavailable { .. }
                        | CompletionInputAttachmentSource::LocalPath { .. }
                )
        };
        request
            .turns
            .iter()
            .flat_map(|run| &run.parts)
            .any(|part| match part {
                CompletionInputPart::Attachment { attachment } => is_image(attachment),
                CompletionInputPart::ToolResult { attachments, .. } => {
                    attachments.iter().any(is_image)
                }
                _ => false,
            })
    }

    pub(super) fn initiator(request: &CompletionRequest) -> &'static str {
        match request.turns.last().map(|m| m.role) {
            Some(Role::User) => "user",
            _ => "agent",
        }
    }

    pub(super) fn chat_messages_for_request(
        &self,
        request: &CompletionRequest,
        assistant_reasoning_field: Option<&str>,
    ) -> Vec<chat_wire::ChatMessage> {
        let mut messages = chat_wire::request_to_chat_messages_with_assistant_reasoning_field(
            request,
            assistant_reasoning_field,
        );
        for message in &mut messages {
            if let Some(tool_calls) = message.tool_calls.as_mut() {
                for tool_call in tool_calls {
                    tool_call.function.name =
                        openai_chat_tool_name(tool_call.function.name.as_str());
                }
            }
        }
        if self.uses_copilot_cache_control() {
            apply_chat_prompt_cache_hints(messages.as_mut_slice());
        }
        messages
    }

    pub(super) fn chat_tools_for_request(
        &self,
        request: &CompletionRequest,
    ) -> Option<Vec<chat_wire::ChatToolDefinition>> {
        (!request.tool_api_functions.is_empty()).then(|| {
            request
                .tool_api_functions
                .iter()
                .cloned()
                .map(|tool| chat_wire::ChatToolDefinition {
                    kind: "function".to_owned(),
                    function: chat_wire::ChatFunctionDefinition {
                        name: openai_chat_tool_name(tool.name.as_str()),
                        description: tool.description,
                        parameters: tool.input_schema,
                    },
                })
                .collect()
        })
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) fn prepare_responses_request(
        &self,
        request: &CompletionRequest,
        stream: bool,
        strip_reasoning_content: bool,
    ) -> Result<(utils::PreparedJsonBody, Option<String>), ProviderError> {
        let (body, image_format, _) =
            self.prepare_responses_request_tracked(request, stream, strip_reasoning_content)?;
        Ok((body, image_format))
    }

    pub(super) fn prepare_responses_request_tracked(
        &self,
        request: &CompletionRequest,
        stream: bool,
        strip_reasoning_content: bool,
    ) -> Result<(utils::PreparedJsonBody, Option<String>, bool), ProviderError> {
        if super::openai_requests::requests_stop_sequences(request) {
            return Err(ProviderError::Config(
                "OpenAI Responses does not support stop sequences".into(),
            ));
        }

        let (instructions, mut input) = self.responses_instructions_and_input(request, true)?;
        if strip_reasoning_content {
            Self::strip_responses_reasoning_content(&mut input);
        }
        let has_plaintext_reasoning = Self::has_plaintext_responses_reasoning(&input);
        let tool_plan = self.responses_tool_plan(request)?;
        let reasoning = Self::responses_reasoning_config(request, request.model.as_ref());
        let codex = self.backend == OpenAiResponsesBackend::ChatgptCodex;
        if self.require_instructions()
            && request
                .request_override
                .body_patch
                .get("instructions")
                .is_some_and(|value| !value.is_string())
        {
            return Err(ProviderError::Config(
                "The Responses dialect requires string instructions".into(),
            ));
        }
        let body = OpenAiResponsesRequest {
            model: request.model.to_string(),
            instructions,
            input,
            tools: tool_plan.tools,
            tool_choice: Some("auto".to_owned()),
            parallel_tool_calls: request.model_supports_parallel_tool_calls.unwrap_or(false),
            include: Self::responses_include(
                tool_plan.include,
                reasoning.as_ref(),
                self.supports_encrypted_reasoning_include(),
            ),
            max_output_tokens: if codex {
                None
            } else {
                request.max_output_tokens
            },
            temperature: if codex { None } else { request.temperature },
            prompt_cache_key: self.responses_cache_key(request),
            previous_response_id: if codex {
                None
            } else {
                request.previous_response_id.clone()
            },
            store: Some(false),
            stream: Some(self.force_stream() || stream),
            top_p: if codex { None } else { request.top_p },
            reasoning,
            service_tier: Self::responses_service_tier(request),
            text: Self::responses_text_config(request),
            client_metadata: None,
        };
        let patch = &request.request_override.body_patch;
        let tools = patch
            .get("tools")
            .map_or(Some(body.tools.as_slice()), |tools| {
                tools.as_array().map(Vec::as_slice)
            });
        let image_format = tools
            .into_iter()
            .flatten()
            .find(|tool| {
                tool.get("type").and_then(serde_json::Value::as_str) == Some("image_generation")
            })
            .and_then(super::openai_requests::image_output_format)
            .map(ToOwned::to_owned);
        let body = self.prepare_body(&body, patch)?;
        Ok((body, image_format, has_plaintext_reasoning))
    }

    pub(super) fn responses_service_tier(request: &CompletionRequest) -> Option<String> {
        request
            .request_override
            .body_patch
            .get("service_tier")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    }

    pub(super) fn responses_include(
        mut include: Vec<String>,
        reasoning: Option<&OpenAiResponsesReasoningConfig>,
        stateless_encrypted_reasoning: bool,
    ) -> Option<Vec<String>> {
        if (reasoning.is_some() || stateless_encrypted_reasoning)
            && !include
                .iter()
                .any(|value| value == "reasoning.encrypted_content")
        {
            include.push("reasoning.encrypted_content".to_owned());
        }
        (!include.is_empty()).then_some(include)
    }

    pub(super) fn responses_reasoning_config(
        request: &CompletionRequest,
        model: &str,
    ) -> Option<OpenAiResponsesReasoningConfig> {
        let effort = chat_wire::reasoning_effort(request.thinking.as_ref(), model);
        let summary = match request.thinking.as_ref() {
            Some(agena_domain::ThinkingRequest::Adaptive { display, .. }) => match display {
                Some(agena_domain::ThinkingDisplay::Omitted) => None,
                _ => Some("auto".to_owned()),
            },
            Some(agena_domain::ThinkingRequest::Budget { .. })
            | Some(agena_domain::ThinkingRequest::Effort { .. }) => Some("auto".to_owned()),
            None | Some(agena_domain::ThinkingRequest::Disabled) => None,
        };
        (effort.is_some() || summary.is_some())
            .then_some(OpenAiResponsesReasoningConfig { effort, summary })
    }

    pub(super) fn responses_text_config(
        request: &CompletionRequest,
    ) -> Option<OpenAiResponsesTextConfig> {
        let verbosity = request.verbosity.clone();
        let format =
            OpenAiResponsesTextFormat::from_response_format(request.response_format.as_ref());
        (verbosity.is_some() || format.is_some())
            .then_some(OpenAiResponsesTextConfig { verbosity, format })
    }

    pub(super) fn responses_instructions_and_input(
        &self,
        request: &CompletionRequest,
        cacheable_instructions: bool,
    ) -> Result<(Option<String>, Vec<OpenAiResponsesInputItem>), ProviderError> {
        let mut instructions = request
            .system
            .as_deref()
            .map(str::trim)
            .filter(|system| !system.is_empty())
            .map(ToOwned::to_owned);
        let mut input = Vec::new();
        if self.require_instructions() {
            instructions.get_or_insert_with(String::new);
        } else if cacheable_instructions
            && self.profile == OpenAiProfile::Standard
            && (self.capability_family == super::CapabilityFamily::OpenAi
                || self.is_official_openai_endpoint())
            && super::openai_requests::is_model_or_variant(request.model.as_ref(), "gpt-6.2")
            && let Some(system) = instructions.take()
        {
            Self::push_responses_text_message(&mut input, "developer", system);
        }

        // A newly completed tool result can reference a call in the compacted prefix.
        if let Some(ProviderCompactionContext::OpenAiResponses { items }) =
            request.provider_compaction.as_ref()
        {
            input.extend(
                items
                    .iter()
                    .filter(|item| {
                        item.get("type").and_then(serde_json::Value::as_str)
                            != Some(COMPACTION_USAGE_ITEM)
                    })
                    .cloned()
                    .map(OpenAiResponsesInputItem::Raw),
            );
        }

        let mut replayed_encrypted_content = HashSet::new();
        let allow_plaintext_replay =
            self.backend == OpenAiResponsesBackend::Api && !self.is_official_openai_endpoint();
        // Plaintext `reasoning_content` replay is only needed for in-progress
        // tool-calling rounds after the latest user message. Replaying prior
        // user turns' unencrypted reasoning items wastes context and causes
        // Responses gateways that validate reasoning items (e.g. requiring `id`
        // or `encrypted_content`) to reject subsequent turns with HTTP 400.
        let last_user_index = request.turns.iter().rposition(|run| run.role == Role::User);
        let mut prior_plaintext = Vec::new();
        for (index, run) in request.turns.iter().enumerate() {
            let in_active_turn = last_user_index.is_none_or(|user_index| index > user_index);
            Self::append_responses_items_for_message(
                &mut input,
                run,
                &mut replayed_encrypted_content,
                (allow_plaintext_replay && in_active_turn).then_some(&mut prior_plaintext),
            );
        }

        validate_responses_input(&input)?;
        Ok((instructions, input))
    }

    pub(super) fn attachment_upload_name(item: &AttachmentItem) -> String {
        wire_message::filename(item)
            .map(str::to_owned)
            .unwrap_or_else(|| item.summary_label())
    }

    pub(super) fn responses_file_content(item: &AttachmentItem) -> Option<OpenAiInputContent> {
        let filename = Some(Self::attachment_upload_name(item));
        match &item.source {
            AttachmentSource::Base64 { .. }
            | AttachmentSource::ProviderData { .. }
            | AttachmentSource::DataUrl { .. } => {
                wire_message::data_url(item).map(|file_data| OpenAiInputContent::File {
                    file_data: Some(file_data),
                    file_id: None,
                    file_url: None,
                    filename,
                })
            }
            AttachmentSource::FileId { file_id } => {
                let file_id = file_id.trim();
                (!file_id.is_empty()).then(|| OpenAiInputContent::File {
                    file_data: None,
                    file_id: Some(file_id.to_owned()),
                    file_url: None,
                    filename,
                })
            }
            AttachmentSource::Url { url } => {
                let file_url = url.trim();
                (!file_url.is_empty()).then(|| OpenAiInputContent::File {
                    file_data: None,
                    file_id: None,
                    file_url: Some(file_url.to_owned()),
                    filename,
                })
            }
            AttachmentSource::LocalPath { .. } | AttachmentSource::Unavailable { .. } => None,
        }
    }

    pub(super) fn responses_content_from_attachment(item: &AttachmentItem) -> OpenAiInputContent {
        match item.kind {
            AttachmentKind::Image => wire_message::media_url(item)
                .map(|image_url| OpenAiInputContent::Image { image_url })
                .unwrap_or_else(|| OpenAiInputContent::InputText {
                    text: wire_message::hint_text(item),
                }),
            AttachmentKind::Audio | AttachmentKind::Video => OpenAiInputContent::InputText {
                text: format!(
                    "Unsupported native {} input for Responses: {}",
                    item.kind,
                    item.summary_label()
                ),
            },
            // `input_file` is the Responses document channel: a gateway parses
            // it as a PDF/Office document. Sending a user-selected text
            // resource (for example a long clipboard paste prepared as a
            // bounded UTF-8 text file) there failed the whole request with
            // "Invalid PDF input", so text-like files must reach the model as
            // text, exactly like the Chat Completions adapter. Binary
            // documents keep the `file` shape.
            AttachmentKind::File if wire_message::attachment_is_text_like(item) => {
                wire_message::attachment_text(item)
                    .map(|text| OpenAiInputContent::InputText { text })
                    .unwrap_or_else(|| OpenAiInputContent::InputText {
                        text: wire_message::hint_text(item),
                    })
            }
            AttachmentKind::Pdf | AttachmentKind::File => Self::responses_file_content(item)
                .unwrap_or_else(|| OpenAiInputContent::InputText {
                    text: wire_message::hint_text(item),
                }),
        }
    }

    pub(super) fn push_responses_text_message(
        input: &mut Vec<OpenAiResponsesInputItem>,
        role: &str,
        text: String,
    ) {
        if text.trim().is_empty() {
            return;
        }

        input.push(OpenAiResponsesInputItem::Message(OpenAiInputMessage::new(
            role,
            vec![OpenAiInputContent::text_for_role(role, text)],
        )));
    }

    pub(super) fn flush_assistant_responses_text(
        input: &mut Vec<OpenAiResponsesInputItem>,
        text_chunks: &mut Vec<String>,
    ) {
        if text_chunks.is_empty() {
            return;
        }

        let text = text_chunks.join("");
        text_chunks.clear();
        Self::push_responses_text_message(input, "assistant", text);
    }

    pub(super) fn push_responses_message_from_parts(
        input: &mut Vec<OpenAiResponsesInputItem>,
        role: &str,
        parts: &[wire_message::WirePart],
    ) {
        let content = Self::responses_input_contents_from_parts(parts);
        if content.is_empty() {
            return;
        }

        input.push(OpenAiResponsesInputItem::Message(OpenAiInputMessage::new(
            role, content,
        )));
    }

    /// OpenAI-style reasoning items carry the chain-of-thought as opaque
    /// `encrypted_content`. Some Responses-compatible gateways validate that
    /// the plaintext `content` array on such items is empty
    /// (`array_above_max_length` on `input[N].content`), so strip `content`
    /// before replay whenever the item already carries encrypted content.
    /// Chat-style `reasoning_content` items (content only, no
    /// `encrypted_content`) are replayed unchanged so models like deepseek
    /// still receive their prior reasoning.
    pub(super) fn sanitize_responses_reasoning_item(
        mut item: serde_json::Value,
    ) -> serde_json::Value {
        if item
            .get("encrypted_content")
            .and_then(serde_json::Value::as_str)
            .is_some_and(|content| !content.trim().is_empty())
            && let Some(object) = item.as_object_mut()
        {
            object.remove("content");
        }
        item
    }

    /// Drop plaintext `content` from encrypted reasoning items and remove
    /// unencrypted plaintext reasoning items completely. Last-resort recovery
    /// for gateways that reject plaintext reasoning replay on Responses input.
    pub(super) fn strip_responses_reasoning_content(input: &mut Vec<OpenAiResponsesInputItem>) {
        input.retain_mut(|item| match item {
            OpenAiResponsesInputItem::Reasoning(value) => {
                let has_encrypted = value
                    .get("encrypted_content")
                    .and_then(serde_json::Value::as_str)
                    .is_some_and(|content| !content.trim().is_empty());
                if has_encrypted {
                    if let Some(object) = value.as_object_mut() {
                        object.remove("content");
                    }
                    true
                } else {
                    false
                }
            }
            _ => true,
        });
    }

    /// True when `input` carries any unencrypted plaintext `reasoning` item.
    pub(super) fn has_plaintext_responses_reasoning(input: &[OpenAiResponsesInputItem]) -> bool {
        input.iter().any(|item| match item {
            OpenAiResponsesInputItem::Reasoning(value) => value
                .get("encrypted_content")
                .and_then(serde_json::Value::as_str)
                .is_none_or(|content| content.trim().is_empty()),
            _ => false,
        })
    }

    /// True when a Responses request should be retried once without plaintext
    /// reasoning items: either the gateway explicitly rejected an oversized
    /// `input[N].content` array, or the request carried unencrypted plaintext
    /// reasoning items and the gateway returned an `InvalidRequest` error.
    pub(super) fn should_retry_without_plaintext_reasoning(
        error: &ProviderError,
        has_plaintext_reasoning: bool,
    ) -> bool {
        if Self::is_reasoning_content_array_error(error) {
            return true;
        }
        has_plaintext_reasoning
            && matches!(
                error,
                ProviderError::HttpStatus {
                    kind: agena_provider::ProviderErrorKind::InvalidRequest,
                    ..
                } | ProviderError::ProviderClassified {
                    kind: agena_provider::ProviderErrorKind::InvalidRequest,
                    ..
                }
            )
    }

    /// True when the provider rejected the request because a reasoning input
    /// item carried a non-empty plaintext `content` array
    /// (`array_above_max_length` on `input[N].content`). Used to decide the
    /// one-shot reasoning-content retry in `complete_stream`.
    pub(super) fn is_reasoning_content_array_error(error: &ProviderError) -> bool {
        let message = match error {
            ProviderError::HttpStatus { body, .. } => body,
            ProviderError::ProviderClassified { message, .. } => message,
            _ => return false,
        };
        message.contains(utils::REASONING_CONTENT_TOO_LONG_SUMMARY)
            || (message.contains("array_above_max_length")
                && message.contains("input[")
                && message.contains(".content"))
    }

    fn append_responses_items_for_message<'a>(
        input: &mut Vec<OpenAiResponsesInputItem>,
        run: &'a CompletionInputRun,
        replayed_encrypted_content: &mut HashSet<&'a str>,
        prior_plaintext: Option<&mut Vec<&'a serde_json::Value>>,
    ) {
        let projected_parts = wire_message::project(run);
        match run.role {
            Role::System => Self::push_responses_text_message(
                input,
                "system",
                session_text_lossy(run, projected_parts.as_slice()),
            ),
            Role::User => {
                if let Some(prior) = prior_plaintext {
                    prior.clear();
                }
                if projected_parts.is_empty() {
                    Self::push_responses_text_message(input, "user", run.as_text_lossy());
                } else {
                    Self::push_responses_message_from_parts(
                        input,
                        "user",
                        projected_parts.as_slice(),
                    );
                }
            }
            Role::Assistant => {
                let has_tool_calls = projected_parts
                    .iter()
                    .any(|part| matches!(part, wire_message::WirePart::ToolCall { .. }));
                let replay_plaintext = prior_plaintext.is_some()
                    && has_tool_calls
                    && run.provider_state.assistant_reasoning_field
                        == Some(agena_domain::AssistantReasoningField::ReasoningContent);
                let mut fresh_plaintext = Vec::new();
                let mut has_encrypted_reasoning = false;
                for item in &run.provider_state.openai_reasoning_items {
                    if item.get("type").and_then(serde_json::Value::as_str) != Some("reasoning") {
                        continue;
                    }
                    if let Some(encrypted) = item
                        .get("encrypted_content")
                        .and_then(serde_json::Value::as_str)
                        .filter(|content| !content.trim().is_empty())
                    {
                        has_encrypted_reasoning = true;
                        // Earlier versions copied the same encrypted item onto later turns.
                        if !replayed_encrypted_content.insert(encrypted) {
                            continue;
                        }
                    } else if replay_plaintext
                        && item
                            .get("content")
                            .and_then(serde_json::Value::as_array)
                            .is_some_and(|content| !content.is_empty())
                    {
                        fresh_plaintext.push(item);
                    } else {
                        continue;
                    }
                    input.push(OpenAiResponsesInputItem::Reasoning(
                        Self::sanitize_responses_reasoning_item(item.clone()),
                    ));
                }
                if let Some(prior) = prior_plaintext {
                    if fresh_plaintext.is_empty()
                        && !has_encrypted_reasoning
                        && projected_parts
                            .iter()
                            .any(|part| matches!(part, wire_message::WirePart::ToolCall { .. }))
                    {
                        // Gateways that translate to Chat require reasoning on each
                        // assistant tool turn, even when it returned no new reasoning.
                        input.extend(
                            prior
                                .iter()
                                .copied()
                                .cloned()
                                .map(OpenAiResponsesInputItem::Reasoning),
                        );
                    } else {
                        *prior = fresh_plaintext;
                    }
                }
                if projected_parts.is_empty() {
                    Self::push_responses_text_message(input, "assistant", run.as_text_lossy());
                } else {
                    let mut text_chunks = Vec::new();
                    let mut calls: Vec<OpenAiResponsesInputItem> = Vec::new();
                    let mut outputs: Vec<OpenAiResponsesInputItem> = Vec::new();
                    let mut pending_output: Option<(String, String, Vec<wire_message::WirePart>)> =
                        None;
                    for part in projected_parts {
                        match part {
                            wire_message::WirePart::Text { text } => {
                                if let Some(output) = pending_output.take() {
                                    Self::flush_responses_function_output(
                                        &mut outputs,
                                        &mut Some(output),
                                    );
                                }
                                text_chunks.push(text);
                            }
                            wire_message::WirePart::Reasoning { .. } => {
                                // Reasoning is replayed through the dedicated
                                // `Reasoning` input item (see the openai_reasoning_items
                                // replay above), never as visible output text.
                            }
                            // A system notice (background-operation notification)
                            // is a genuine mid-conversation `system` message —
                            // never the assistant's own reply text. Flush the
                            // accumulated assistant turn (text, calls, outputs)
                            // first so the notice lands after it in order, then
                            // open a fresh assistant grouping.
                            wire_message::WirePart::SystemMessage { text } => {
                                if let Some(output) = pending_output.take() {
                                    Self::flush_responses_function_output(
                                        &mut outputs,
                                        &mut Some(output),
                                    );
                                }
                                Self::flush_assistant_responses_text(input, &mut text_chunks);
                                input.append(&mut calls);
                                input.append(&mut outputs);
                                Self::push_responses_text_message(input, "system", text);
                            }
                            wire_message::WirePart::Attachment { item } => {
                                if let Some((_, _, extra_parts)) = pending_output.as_mut() {
                                    extra_parts.push(wire_message::WirePart::Attachment { item });
                                } else {
                                    text_chunks.push(wire_message::hint_text(&item));
                                }
                            }
                            wire_message::WirePart::ToolCall {
                                id,
                                function,
                                arguments_json,
                            } => {
                                if let Some(output) = pending_output.take() {
                                    Self::flush_responses_function_output(
                                        &mut outputs,
                                        &mut Some(output),
                                    );
                                }
                                if let Some(call_id) = responses_input_call_id(id.as_str()) {
                                    calls.push(OpenAiResponsesInputItem::FunctionCall(
                                        OpenAiFunctionCallItem {
                                            kind: "function_call",
                                            call_id,
                                            namespace: None,
                                            name: function.function_name().to_owned(),
                                            arguments: arguments_json,
                                        },
                                    ));
                                }
                            }
                            wire_message::WirePart::ToolResult {
                                tool_call_id,
                                output_json,
                                attachments,
                                ..
                            } => {
                                if let Some(output) = pending_output.take() {
                                    Self::flush_responses_function_output(
                                        &mut outputs,
                                        &mut Some(output),
                                    );
                                }
                                if let Some(call_id) =
                                    responses_input_call_id(tool_call_id.as_ref())
                                {
                                    pending_output = Some((
                                        call_id,
                                        output_json,
                                        attachments
                                            .into_iter()
                                            .map(|item| wire_message::WirePart::Attachment { item })
                                            .collect(),
                                    ));
                                }
                            }
                        }
                    }
                    if let Some(output) = pending_output.take() {
                        Self::flush_responses_function_output(&mut outputs, &mut Some(output));
                    }
                    // OpenAI-compatible gateways that translate the Responses
                    // input into Chat Completions messages before reaching a
                    // reasoning model (for example the Console Go / codex route)
                    // turn every `function_call` into its own assistant message
                    // that must carry the preceding reasoning item. Emit all
                    // function calls before their outputs — Responses correlates
                    // them by `call_id`, so the reordering is semantically
                    // identical — so a parallel tool turn replays as one
                    // assistant message with the reasoning intact instead of an
                    // interleaved call/output stream that drops the reasoning
                    // on the second call.
                    Self::flush_assistant_responses_text(input, &mut text_chunks);
                    input.extend(calls);
                    input.extend(outputs);
                }
            }
            Role::Tool => {
                for part in projected_parts {
                    if let wire_message::WirePart::ToolResult {
                        tool_call_id,
                        output_json,
                        attachments,
                        ..
                    } = part
                        && let Some(call_id) = responses_input_call_id(tool_call_id.as_ref())
                    {
                        input.push(OpenAiResponsesInputItem::FunctionCallOutput(
                            OpenAiFunctionCallOutputItem {
                                kind: "function_call_output",
                                call_id,
                                output: Self::multimodal_function_output_value(
                                    output_json.as_str(),
                                    &attachments
                                        .into_iter()
                                        .map(|item| wire_message::WirePart::Attachment { item })
                                        .collect::<Vec<_>>(),
                                ),
                            },
                        ));
                    }
                }
            }
        }
    }

    pub(super) fn responses_input_contents_from_parts(
        parts: &[wire_message::WirePart],
    ) -> Vec<OpenAiInputContent> {
        parts
            .iter()
            .map(|part| match part {
                wire_message::WirePart::Text { text } => {
                    OpenAiInputContent::InputText { text: text.clone() }
                }
                wire_message::WirePart::Reasoning { text } => {
                    OpenAiInputContent::InputText { text: text.clone() }
                }
                wire_message::WirePart::SystemMessage { text } => {
                    OpenAiInputContent::InputText { text: text.clone() }
                }
                wire_message::WirePart::Attachment { item } => {
                    Self::responses_content_from_attachment(item)
                }
                wire_message::WirePart::ToolCall { function, .. } => {
                    OpenAiInputContent::InputText {
                        text: format!("[tool_call:{}]", function.function_name()),
                    }
                }
                wire_message::WirePart::ToolResult { tool_call_id, .. } => {
                    OpenAiInputContent::InputText {
                        text: format!("[tool_result:{tool_call_id}]"),
                    }
                }
            })
            .collect()
    }

    pub(super) fn multimodal_function_output_value(
        output_json: &str,
        extra_parts: &[wire_message::WirePart],
    ) -> serde_json::Value {
        if extra_parts.is_empty() {
            return serde_json::Value::String(output_json.to_owned());
        }

        let mut content = Vec::new();
        if !output_json.trim().is_empty() {
            content.push(OpenAiInputContent::InputText {
                text: output_json.to_owned(),
            });
        }
        content.extend(Self::responses_input_contents_from_parts(extra_parts));
        serde_json::to_value(content).expect("openai function_call_output content should serialize")
    }

    pub(super) fn flush_responses_function_output(
        input: &mut Vec<OpenAiResponsesInputItem>,
        pending_output: &mut Option<(String, String, Vec<wire_message::WirePart>)>,
    ) {
        let Some((call_id, output_json, extra_parts)) = pending_output.take() else {
            return;
        };
        input.push(OpenAiResponsesInputItem::FunctionCallOutput(
            OpenAiFunctionCallOutputItem {
                kind: "function_call_output",
                call_id,
                output: Self::multimodal_function_output_value(
                    output_json.as_str(),
                    extra_parts.as_slice(),
                ),
            },
        ));
    }

    pub(super) async fn send_json<R>(
        &self,
        operation: &str,
        target: OpenAiEndpoint<'_>,
        body: &utils::PreparedJsonBody,
        context: RequestHeaderContext<'_>,
    ) -> Result<R, ProviderError>
    where
        R: for<'de> Deserialize<'de> + Send + 'static,
    {
        let (response, _) = self
            .send_openai_request(
                RESPONSES_ADAPTER_KIND,
                operation,
                target,
                Some(body),
                context,
                false,
            )
            .await?;
        utils::parse_json_response_logged(
            self.id.as_str(),
            RESPONSES_ADAPTER_KIND,
            operation,
            response,
        )
        .await
    }

    pub(super) fn responses_cache_key(&self, request: &CompletionRequest) -> Option<String> {
        match self.rules.prompt_cache_mode {
            None | Some(PromptCacheMode::Auto | PromptCacheMode::BodyKey) => {
                request.prompt_cache_key.clone()
            }
            _ => None,
        }
    }

    pub(super) fn resolved_headers(
        &self,
        context: RequestHeaderContext<'_>,
    ) -> HashMap<String, String> {
        let mut headers = if let Some(request_headers) = context.request_headers {
            utils::merged_request_headers(&self.extra_headers, request_headers)
        } else {
            self.extra_headers.clone()
        };
        let codex = self.backend == OpenAiResponsesBackend::ChatgptCodex;
        if let Some(metadata) = context.responses_api_metadata {
            for (name, value) in [
                (
                    self.rules
                        .session_id_header
                        .as_deref()
                        .or(codex.then_some("session-id")),
                    &metadata.session_id,
                ),
                (
                    self.rules
                        .thread_id_header
                        .as_deref()
                        .or(codex.then_some("thread-id")),
                    &metadata.thread_id,
                ),
            ] {
                if let Some(name) = name {
                    utils::insert_header_case_insensitive(&mut headers, name, value);
                }
            }
        }

        let copilot = self.profile == OpenAiProfile::GithubCopilot;
        if copilot {
            utils::ensure_header_case_insensitive(&mut headers, "Openai-Intent", || {
                "conversation-edits".to_owned()
            });
        }
        if let Some(name) = self
            .rules
            .initiator_header
            .as_deref()
            .or(copilot.then_some("x-initiator"))
        {
            utils::insert_header_case_insensitive(&mut headers, name, context.initiator_header());
        }
        if context.vision_request
            && let Some(name) = self
                .rules
                .vision_header
                .as_deref()
                .or(copilot.then_some("Copilot-Vision-Request"))
        {
            utils::insert_header_case_insensitive(&mut headers, name, "true");
        }

        let affinity = match self.rules.prompt_cache_mode {
            Some(PromptCacheMode::XSessionAffinity) => {
                context.cache_key.map(|key| ("x-session-affinity", key))
            }
            Some(PromptCacheMode::XGrokConvId) => {
                context.cache_key.map(|key| ("x-grok-conv-id", key))
            }
            None | Some(PromptCacheMode::Auto) => context.session_affinity_header().map(|key| {
                let header = if self.is_xai_endpoint() {
                    "x-grok-conv-id"
                } else {
                    "x-session-affinity"
                };
                (header, key)
            }),
            _ => None,
        };
        if let Some((name, affinity)) = affinity.filter(|(_, value)| !value.trim().is_empty()) {
            utils::insert_header_case_insensitive(&mut headers, name, affinity);
        }
        headers
    }

    pub(super) fn provider_model_from_listed_model(
        &self,
        model: OpenAiListedModel,
    ) -> Option<Model> {
        match model {
            OpenAiListedModel::Compatible(model) => {
                if self.copilot_model_list()
                    && (!model.copilot.visible() || model.copilot.uses_messages_endpoint())
                {
                    return None;
                }

                let metadata = model.metadata();
                let model_id = ModelId::try_new(model.id).ok()?;
                let mut capabilities = self.runtime_model_capabilities(&model_id);
                if self.copilot_model_list() {
                    capabilities = model
                        .copilot
                        .capabilities()
                        .merged_with_fallbacks_from(&capabilities);
                }

                let display_name = model
                    .display_name
                    .or(model.name)
                    .and_then(|value| utils::normalize_optional_text(Some(value)));
                Some(Model {
                    provider_id: ProviderId::new(self.id.as_str()),
                    adapter_id: None,
                    id: model_id,
                    catalog_model_id: None,
                    display_name,
                    native_compaction: self.supports_compact(),
                    capabilities,
                    metadata,
                    thinking_modes: Vec::new(),
                    speed_modes: BTreeMap::new(),
                })
            }
            OpenAiListedModel::Recommended(model) => {
                let metadata = model.metadata();
                let display_name = model
                    .display_name
                    .or(model.name)
                    .and_then(|value| utils::normalize_optional_text(Some(value)));
                let model_id = ModelId::try_new(model.id).ok()?;
                let capabilities = self.runtime_model_capabilities(&model_id);
                Some(Model {
                    provider_id: ProviderId::new(self.id.as_str()),
                    adapter_id: None,
                    id: model_id,
                    catalog_model_id: None,
                    display_name,
                    native_compaction: self.supports_compact(),
                    capabilities,
                    metadata,
                    thinking_modes: Vec::new(),
                    speed_modes: BTreeMap::new(),
                })
            }
            OpenAiListedModel::Codex(model) => {
                let thinking_modes = model.thinking_modes();
                let metadata = model.metadata();
                let capabilities = model.capabilities();
                let display_name =
                    utils::normalize_optional_text(model.display_name.or(model.name));
                let model_id = ModelId::try_new(model.slug).ok()?;
                let capabilities = capabilities
                    .merged_with_fallbacks_from(&self.runtime_model_capabilities(&model_id));
                Some(Model {
                    provider_id: ProviderId::new(self.id.as_str()),
                    adapter_id: None,
                    id: model_id,
                    catalog_model_id: None,
                    display_name,
                    native_compaction: self.supports_compact(),
                    capabilities,
                    metadata,
                    thinking_modes,
                    speed_modes: BTreeMap::new(),
                })
            }
        }
    }
}

#[cfg(test)]
mod responses_attachment_tests {
    use super::*;

    fn attachment(kind: AttachmentKind, mime: &str, filename: &str, body: &str) -> AttachmentItem {
        AttachmentItem {
            kind,
            mime: mime.to_owned(),
            source: AttachmentSource::ProviderData {
                route: "media-route:test".to_owned(),
                // Pre-encoded payloads keep this test independent of the
                // adapter crate's dependency graph.
                data: body.to_owned(),
            },
            filename: Some(filename.to_owned()),
            title: None,
            size_bytes: Some(body.len() as u64),
            sha256: None,
            width: None,
            height: None,
            duration_ms: None,
            page_count: None,
        }
    }

    /// `input_file` is the Responses document channel and the gateway parses
    /// those bytes as a PDF/Office document. A text resource (for example a
    /// long clipboard paste prepared as a UTF-8 text file) sent there failed
    /// the entire request with "Invalid PDF input", so the user's message and
    /// its reply were lost instead of delivered.
    #[test]
    fn text_file_attachment_reaches_responses_as_text() {
        let item = attachment(
            AttachmentKind::File,
            "text/plain",
            "clipboard-paste-1.txt",
            "cGFzdGVkIGNsaXBib2FyZCB0YXNrIGJvZHk=",
        );
        let content = OpenAiTransport::responses_content_from_attachment(&item);
        let value = serde_json::to_value(&content).unwrap();
        assert_eq!(
            value["type"], "input_text",
            "plain text must not use input_file"
        );
        assert_eq!(value["text"], "pasted clipboard task body");
    }

    #[test]
    fn binary_document_attachment_keeps_the_responses_file_channel() {
        let item = attachment(
            AttachmentKind::Pdf,
            "application/pdf",
            "report.pdf",
            "JVBERi0xLjQK",
        );
        let content = OpenAiTransport::responses_content_from_attachment(&item);
        let value = serde_json::to_value(&content).unwrap();
        assert_eq!(value["type"], "input_file");
        assert!(
            value["file_data"]
                .as_str()
                .is_some_and(|data| data.starts_with("data:application/pdf;base64,"))
        );
    }
}
