use agena_domain::{ModelId, ProviderId, Role, ThinkingRequest};
use agena_provider::{
    AnthropicBinarySource, AnthropicMessage, AnthropicTextBlock, AnthropicThinkingBlockState,
    AnthropicUsage, CompletionFinishReason, CompletionRequest, CompletionResponse,
    CompletionStreamEvent, CompletionToolCall, anthropic_budget_effort,
    anthropic_budget_for_effort, anthropic_thinking_budget, anthropic_thinking_metadata,
    anthropic_wire_tool_name, json_value_to_string, map_anthropic_usage,
    merge_anthropic_cache_creation_usage, merge_provider_metadata,
};
use agena_provider_bedrock_streaming::decode_bedrock_anthropic_event_stream;
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::BTreeMap;

use crate::provider::{prompt_cache, utils, wire_message};
use agena_runtime_contracts::part::{AttachmentItem, AttachmentKind};
use agena_runtime_provider::provider::core::CompletionEventStream;

use super::{
    ADAPTER_KIND, AmazonBedrockAdapter, EVENTSTREAM_CONTENT_TYPE, JSON_CONTENT_TYPE, PROVIDER_ID,
    ProviderError,
    bedrock_adapter::open_event_stream,
    bedrock_finish_reason,
    errors::{aws_stream_error, malformed_response},
    native_stream::{NativeToolCalls, text_event},
};

const BEDROCK_ANTHROPIC_VERSION: &str = "bedrock-2023-05-31";
const INVOKE_IMAGE_LIMIT: usize = 3_750_000;
const INVOKE_BODY_LIMIT: usize = 25_000_000;
const ANTHROPIC_CACHE_SLOTS: usize = 4;
const ANTHROPIC_CACHE_LOOKBACK: usize = 20;
const ANTHROPIC_STABLE_ANCHOR_STRIDE: usize = 16;

impl AmazonBedrockAdapter {
    fn parse_anthropic_completion(
        &self,
        payload: BedrockAnthropicMessagesResponse,
        fallback_model: &ModelId,
    ) -> Result<CompletionResponse, ProviderError> {
        let text = payload
            .content
            .iter()
            .filter(|block| block.kind == "text")
            .filter_map(|block| block.text.clone())
            .collect::<Vec<_>>()
            .join("");
        let reasoning_text = payload
            .content
            .iter()
            .filter(|block| block.kind == "thinking")
            .filter_map(|block| block.thinking.clone())
            .collect::<Vec<_>>()
            .join("");

        let tool_calls = payload
            .content
            .iter()
            .filter(|block| block.kind == "tool_use")
            .map(|block| {
                let id = utils::normalize_optional_text(block.id.clone()).ok_or_else(|| {
                    ProviderError::Provider(
                        "amazon-bedrock anthropic response returned tool_use without id".to_owned(),
                    )
                })?;

                let name = utils::optional_non_empty(block.name.clone()).ok_or_else(|| {
                    ProviderError::Provider(
                        "amazon-bedrock anthropic response returned tool_use without name"
                            .to_owned(),
                    )
                })?;

                Ok(CompletionToolCall::Function {
                    id,
                    name,
                    arguments_json: block
                        .input
                        .as_ref()
                        .map(json_value_to_string)
                        .unwrap_or_else(|| "{}".to_owned()),
                })
            })
            .collect::<Result<Vec<_>, ProviderError>>()?;
        let finish_reason = CompletionFinishReason::normalize_with_tool_calls(
            bedrock_finish_reason(payload.stop_reason.as_deref()),
            !tool_calls.is_empty(),
        );

        if text.is_empty() && tool_calls.is_empty() && finish_reason.is_none() {
            return Err(ProviderError::Provider(
                "amazon-bedrock anthropic completion payload was empty without finish reason"
                    .to_owned(),
            ));
        }

        let provider_metadata = bedrock_anthropic_metadata(payload.id, payload.content.as_slice());
        Ok(CompletionResponse {
            provider_id: ProviderId::new(PROVIDER_ID),
            model: ModelId::new(payload.model.unwrap_or_else(|| fallback_model.to_string())),
            text,
            reasoning_text: (!reasoning_text.is_empty()).then_some(reasoning_text),
            finish_reason,
            tool_calls,
            usage: payload.usage.map(map_anthropic_usage),
            provider_metadata,
        })
    }

    fn anthropic_tools(
        tools: &[agena_provider::ToolApiDefinition],
    ) -> Vec<BedrockAnthropicToolDefinition> {
        tools
            .iter()
            .cloned()
            .map(|tool| BedrockAnthropicToolDefinition {
                name: anthropic_wire_tool_name(tool.name.as_str()),
                description: tool.description,
                input_schema: tool.input_schema,
                cache_control: None,
                eager_input_streaming: None,
            })
            .collect()
    }

    fn anthropic_content_to_blocks(
        run: &agena_provider::CompletionInputRun,
    ) -> Vec<AnthropicTextBlock> {
        let projected = wire_message::project(run);
        Self::anthropic_blocks_from_projected_parts(projected.as_slice())
    }

    fn anthropic_thinking_blocks_from_message(
        run: &agena_provider::CompletionInputRun,
    ) -> Vec<AnthropicTextBlock> {
        run.provider_state
            .anthropic_thinking_blocks
            .iter()
            .filter_map(|block| {
                let block = match serde_json::from_value::<BedrockResponseContentBlock>(block.clone())
                    .map(BedrockResponseContentBlock::into_block)
                {
                    Ok(block) => block,
                    Err(error) => {
                        tracing::warn!(
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "decode a persisted Bedrock Anthropic thinking block",
                                &error,
                            ),
                            "malformed Bedrock Anthropic thinking block was not replayed"
                        );
                        return None;
                    }
                };
                match block.kind.as_str() {
                    "thinking"
                        if block
                            .signature
                            .as_deref()
                            .is_some_and(|value| !value.trim().is_empty()) =>
                    {
                        Some(block)
                    }
                    "redacted_thinking"
                        if block
                            .data
                            .as_deref()
                            .is_some_and(|value| !value.trim().is_empty()) =>
                    {
                        Some(block)
                    }
                    _ => None,
                }
            })
            .collect()
    }

    fn anthropic_blocks_from_projected_parts(
        projected: &[wire_message::WirePart],
    ) -> Vec<AnthropicTextBlock> {
        let mut blocks = Vec::new();
        for part in projected {
            match part {
                wire_message::WirePart::Text { text } => {
                    blocks.push(AnthropicTextBlock::text(text.clone()));
                }
                // Thinking is replayed in signed provider blocks from the message state.
                wire_message::WirePart::Reasoning { .. } => {}
                // A system notice (background-operation notification) rides the
                // assistant message as a text block: Bedrock's Anthropic
                // Messages API has no mid-conversation system message.
                wire_message::WirePart::SystemMessage { text } => {
                    blocks.push(AnthropicTextBlock::text(text.clone()));
                }
                wire_message::WirePart::Attachment { item } => {
                    blocks.push(Self::anthropic_attachment_block(item));
                }
                wire_message::WirePart::ToolCall {
                    id,
                    function,
                    arguments_json,
                } => blocks.push(AnthropicTextBlock::tool_use(
                    id.clone(),
                    anthropic_wire_tool_name(function.function_name()),
                    arguments_json.clone(),
                )),
                wire_message::WirePart::ToolResult {
                    tool_call_id,
                    output_json,
                    attachments,
                    ..
                } => blocks.push(Self::anthropic_media_tool_result(
                    tool_call_id.clone(),
                    output_json.clone(),
                    attachments,
                )),
            }
        }

        blocks
    }

    fn anthropic_assistant_messages_from_parts(
        run: &agena_provider::CompletionInputRun,
    ) -> Vec<AnthropicMessage> {
        let projected = wire_message::project(run);
        if !projected
            .iter()
            .any(|part| matches!(part, wire_message::WirePart::ToolResult { .. }))
        {
            let mut content = Self::anthropic_thinking_blocks_from_message(run);
            content.extend(Self::anthropic_blocks_from_projected_parts(
                projected.as_slice(),
            ));
            return vec![AnthropicMessage {
                role: "assistant".to_owned(),
                content,
            }];
        }

        let mut messages = Vec::new();
        let mut buffered = Vec::<wire_message::WirePart>::new();
        for part in &projected {
            match part {
                wire_message::WirePart::ToolResult {
                    tool_call_id,
                    output_json,
                    attachments,
                    ..
                } if !tool_call_id.trim().is_empty() => {
                    Self::flush_anthropic_assistant_blocks(run, &mut messages, &mut buffered);
                    Self::push_anthropic_request_message(
                        &mut messages,
                        AnthropicMessage {
                            role: "user".to_owned(),
                            content: vec![Self::anthropic_media_tool_result(
                                tool_call_id.clone(),
                                output_json.clone(),
                                attachments,
                            )],
                        },
                    );
                }
                wire_message::WirePart::ToolResult { output_json, .. } => {
                    buffered.push(wire_message::WirePart::Text {
                        text: output_json.clone(),
                    });
                }
                other => buffered.push(other.clone()),
            }
        }
        Self::flush_anthropic_assistant_blocks(run, &mut messages, &mut buffered);

        messages
    }

    fn anthropic_tool_messages_from_parts(
        run: &agena_provider::CompletionInputRun,
    ) -> Vec<AnthropicMessage> {
        let content =
            wire_message::project(run)
                .into_iter()
                .filter_map(|part| match part {
                    wire_message::WirePart::ToolResult {
                        tool_call_id,
                        output_json,
                        attachments,
                        ..
                    } if !tool_call_id.trim().is_empty() => Some(
                        Self::anthropic_media_tool_result(tool_call_id, output_json, &attachments),
                    ),
                    _ => None,
                })
                .collect::<Vec<_>>();
        (!content.is_empty())
            .then(|| AnthropicMessage {
                role: "user".to_owned(),
                content,
            })
            .into_iter()
            .collect()
    }

    fn push_anthropic_request_message(
        messages: &mut Vec<AnthropicMessage>,
        mut message: AnthropicMessage,
    ) {
        if message.content.is_empty() {
            return;
        }
        if message.role == "user"
            && let Some(previous) = messages.last_mut()
            && previous.role == "user"
        {
            previous.content.append(&mut message.content);
            return;
        }
        messages.push(message);
    }

    fn extend_anthropic_request_messages(
        messages: &mut Vec<AnthropicMessage>,
        extension: impl IntoIterator<Item = AnthropicMessage>,
    ) {
        for message in extension {
            Self::push_anthropic_request_message(messages, message);
        }
    }

    fn flush_anthropic_assistant_blocks(
        run: &agena_provider::CompletionInputRun,
        messages: &mut Vec<AnthropicMessage>,
        buffered: &mut Vec<wire_message::WirePart>,
    ) {
        if buffered.is_empty() {
            return;
        }
        let content = Self::anthropic_blocks_from_projected_parts(buffered.as_slice());
        buffered.clear();
        if content.is_empty() {
            return;
        }
        let mut content = content;
        if !messages.iter().any(|run| run.role == "assistant") {
            let mut thinking = Self::anthropic_thinking_blocks_from_message(run);
            thinking.append(&mut content);
            content = thinking;
        }
        Self::push_anthropic_request_message(
            messages,
            AnthropicMessage {
                role: "assistant".to_owned(),
                content,
            },
        );
    }

    fn anthropic_attachment_block(item: &AttachmentItem) -> AnthropicTextBlock {
        let block = match item.kind {
            AttachmentKind::Image => {
                Self::anthropic_binary_source(item).map(AnthropicTextBlock::image)
            }
            AttachmentKind::Pdf => {
                Self::anthropic_binary_source(item).map(AnthropicTextBlock::document)
            }
            AttachmentKind::File => {
                wire_message::attachment_text(item).map(AnthropicTextBlock::text)
            }
            AttachmentKind::Audio | AttachmentKind::Video => None,
        };
        block.unwrap_or_else(|| AnthropicTextBlock::text(wire_message::hint_text(item)))
    }

    fn anthropic_media_tool_result(
        call_id: impl Into<String>,
        output: impl Into<String>,
        attachments: &[AttachmentItem],
    ) -> AnthropicTextBlock {
        let output = output.into();
        let mut result = AnthropicTextBlock::tool_result(call_id, &output);
        if !attachments.is_empty() {
            let mut blocks = vec![AnthropicTextBlock::text(output)];
            blocks.extend(attachments.iter().map(Self::anthropic_attachment_block));
            result.content =
                Some(serde_json::to_value(blocks).expect("media blocks are serializable"));
        }
        result
    }

    fn anthropic_binary_source(item: &AttachmentItem) -> Option<AnthropicBinarySource> {
        wire_message::base64_with_mime(item)
            .map(|(media_type, data)| AnthropicBinarySource::base64(media_type, data))
    }

    fn apply_anthropic_prompt_cache_hints(
        system: &mut [AnthropicTextBlock],
        tools: &mut [BedrockAnthropicToolDefinition],
        messages: &mut [AnthropicMessage],
        ttl: Option<&str>,
    ) {
        let control = match ttl {
            Some(ttl) => prompt_cache::PromptCacheControl::ephemeral_with_ttl(ttl),
            None => prompt_cache::PromptCacheControl::ephemeral(),
        };
        let mut remaining = ANTHROPIC_CACHE_SLOTS;

        if let Some(tool) = tools.last_mut() {
            add_anthropic_cache_breakpoint(&mut tool.cache_control, &control, &mut remaining);
        }

        if let Some(block) = system
            .iter_mut()
            .rev()
            .find(|block| anthropic_cache_eligible_block(block))
        {
            add_anthropic_cache_breakpoint(&mut block.cache_control, &control, &mut remaining);
        }

        let mut positions = Vec::new();
        let mut position = 0usize;
        for (message_index, message) in messages.iter().enumerate() {
            let is_user = message.role == "user";
            let mut previous_tool_kind = None;
            for (block_index, block) in message.content.iter().enumerate() {
                let tool_kind = match block.kind.as_str() {
                    "tool_use" => Some("tool_use"),
                    "tool_result" => Some("tool_result"),
                    _ => None,
                };
                // Anthropic counts a run of parallel calls or results as one
                // position in the cache lookback.
                if tool_kind.is_none() || tool_kind != previous_tool_kind {
                    position += 1;
                }
                previous_tool_kind = tool_kind;
                if anthropic_cache_eligible_block(block) {
                    positions.push(AnthropicCachePosition {
                        message: message_index,
                        block: block_index,
                        position,
                        user: is_user && tool_kind != Some("tool_result"),
                    });
                }
            }
        }

        if let Some(tail) = positions.last() {
            // A user prefix stays put across tool follow-ups. For longer suffixes,
            // keep an earlier eligible position in the advancing tail's window.
            let start = tail.position.saturating_sub(ANTHROPIC_CACHE_LOOKBACK - 1);
            let window = positions
                .iter()
                .rev()
                .skip(1)
                .take_while(|point| point.position >= start);
            let stable = window
                .clone()
                .find(|point| point.user)
                .or_else(|| {
                    window.clone().find(|point| {
                        point.position < tail.position
                            && point.position % ANTHROPIC_STABLE_ANCHOR_STRIDE == 0
                    })
                })
                .or_else(|| window.last());
            if let Some(stable) = stable {
                add_anthropic_cache_breakpoint(
                    &mut messages[stable.message].content[stable.block].cache_control,
                    &control,
                    &mut remaining,
                );
            }
            add_anthropic_cache_breakpoint(
                &mut messages[tail.message].content[tail.block].cache_control,
                &control,
                &mut remaining,
            );
        }
    }

    fn build_anthropic_request(
        request: CompletionRequest,
    ) -> (ModelId, BedrockAnthropicMessagesRequest) {
        let model = request.model.clone();

        let mut system_chunks = Vec::new();
        if let Some(system) = request.system.as_ref().filter(|s| !s.trim().is_empty()) {
            system_chunks.push(AnthropicTextBlock::text(system.clone()));
        }
        let mut tools = (!request.tool_api_functions.is_empty())
            .then(|| Self::anthropic_tools(request.tool_api_functions.as_slice()));

        let mut messages = Vec::new();
        for msg in request.turns {
            match msg.role {
                Role::System => {
                    if let Some(text) =
                        crate::provider::format_inline_system_reminder(&msg.as_text_lossy())
                    {
                        Self::push_anthropic_request_message(
                            &mut messages,
                            AnthropicMessage {
                                role: "user".to_owned(),
                                content: vec![AnthropicTextBlock::text(text)],
                            },
                        );
                    }
                }
                Role::Assistant => Self::extend_anthropic_request_messages(
                    &mut messages,
                    Self::anthropic_assistant_messages_from_parts(&msg),
                ),
                Role::User => Self::push_anthropic_request_message(
                    &mut messages,
                    AnthropicMessage {
                        role: "user".to_owned(),
                        content: Self::anthropic_content_to_blocks(&msg),
                    },
                ),
                Role::Tool => Self::extend_anthropic_request_messages(
                    &mut messages,
                    Self::anthropic_tool_messages_from_parts(&msg),
                ),
            }
        }

        let cache_ttl = request
            .request_override
            .body_patch
            .get("cache_control")
            .filter(|cc| cc["type"] == "ephemeral")
            .and_then(|cc| cc.get("ttl"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|ttl| !ttl.is_empty());
        Self::apply_anthropic_prompt_cache_hints(
            system_chunks.as_mut_slice(),
            tools.as_deref_mut().unwrap_or(&mut []),
            messages.as_mut_slice(),
            cache_ttl,
        );

        let max_tokens = request.max_output_tokens.unwrap_or(4096);
        let thinking_parts =
            bedrock_anthropic_thinking_parts(model.as_ref(), request.thinking.as_ref(), max_tokens);
        let omit_sampling = thinking_parts.include_thinking()
            || !Self::anthropic_model_supports_sampling_parameters(model.as_ref());

        (
            model,
            BedrockAnthropicMessagesRequest {
                anthropic_version: BEDROCK_ANTHROPIC_VERSION.to_owned(),
                anthropic_beta: thinking_parts.anthropic_beta,
                max_tokens,
                system: (!system_chunks.is_empty()).then_some(system_chunks),
                messages,
                tools,
                thinking: thinking_parts.thinking,
                output_config: thinking_parts.output_config,
                temperature: (!omit_sampling).then_some(request.temperature).flatten(),
                top_p: (!omit_sampling).then_some(request.top_p).flatten(),
                top_k: (!omit_sampling).then_some(request.top_k).flatten(),
                stop_sequences: request.stop_sequences,
            },
        )
    }

    fn anthropic_invoke_headers(stream: bool) -> Vec<(String, String)> {
        let mut headers = vec![
            (
                reqwest::header::CONTENT_TYPE.as_str().to_owned(),
                JSON_CONTENT_TYPE.to_owned(),
            ),
            (
                reqwest::header::ACCEPT.as_str().to_owned(),
                if stream {
                    EVENTSTREAM_CONTENT_TYPE.to_owned()
                } else {
                    JSON_CONTENT_TYPE.to_owned()
                },
            ),
        ];

        if stream {
            headers.push((
                "x-amzn-bedrock-accept".to_owned(),
                JSON_CONTENT_TYPE.to_owned(),
            ));
        }

        headers
    }

    fn anthropic_model_uses_adaptive_thinking(model: &str) -> bool {
        let normalized = model.to_ascii_lowercase();
        normalized.contains("claude-opus-4-7")
            || normalized.contains("claude-opus-4.7")
            || normalized.contains("claude-opus-4-6")
            || normalized.contains("claude-opus-4.6")
            || normalized.contains("claude-sonnet-4-6")
            || normalized.contains("claude-sonnet-4.6")
            || normalized.contains("claude-fable-5")
            || normalized.contains("claude-mythos-5")
            || normalized.contains("claude-mythos-preview")
    }

    fn anthropic_model_supports_sampling_parameters(model: &str) -> bool {
        let normalized = model.to_ascii_lowercase();
        !(normalized.contains("claude-fable-5")
            || normalized.contains("claude-mythos-5")
            || normalized.contains("claude-mythos-preview")
            || normalized.contains("claude-opus-4-7")
            || normalized.contains("claude-opus-4.7"))
    }

    async fn send_anthropic(
        &self,
        operation: &str,
        mut request: CompletionRequest,
        stream: bool,
    ) -> Result<(ModelId, reqwest::Response, bool), ProviderError> {
        let (model, body, headers, include_thinking) = utils::prepare_request_with(move || {
            let request_override = std::mem::take(&mut request.request_override);
            let (model, body) = Self::build_anthropic_request(request);
            validate_invoke_image_blocks(&body)?;
            let include_thinking = body.thinking.as_ref().is_some_and(|thinking| {
                !matches!(thinking, BedrockAnthropicThinkingConfig::Disabled)
            });
            let body = utils::prepare_request_body_sync(&body, &request_override.body_patch)?;
            validate_invoke_body_size(body.bytes().len())?;
            let mut headers = Self::anthropic_invoke_headers(stream);
            headers.extend(request_override.headers);
            Ok((model, body, headers, include_thinking))
        })
        .await?;

        let action = if stream {
            "invoke-with-response-stream"
        } else {
            "invoke"
        };
        let response = self
            .send_request(
                operation,
                reqwest::Method::POST,
                Some(&body),
                headers,
                |endpoint_override| self.model_endpoint(&model, action, endpoint_override),
            )
            .await?;
        Ok((model, response, include_thinking))
    }

    pub(super) async fn complete_anthropic(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        const OPERATION: &str = "complete.native_anthropic";
        let (model, response, _) = self.send_anthropic(OPERATION, request, false).await?;
        let payload =
            utils::parse_json_response_logged(PROVIDER_ID, ADAPTER_KIND, OPERATION, response)
                .await?;
        self.parse_anthropic_completion(payload, &model)
    }

    pub(super) async fn complete_stream_anthropic(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionEventStream, ProviderError> {
        const OPERATION: &str = "complete_stream.native_anthropic";
        let (model, response, include_thinking) =
            self.send_anthropic(OPERATION, request, true).await?;
        open_event_stream(OPERATION, &response)?;
        let static_credentials = self.static_aws_credentials;
        let mut receiver = decode_bedrock_anthropic_event_stream(response);
        let stream = async_stream::try_stream! {
            let mut reducer = AnthropicStream::new(model, include_thinking);
            while let Some(item) = receiver.next().await {
                let event = item.map_err(|error| aws_stream_error(error, static_credentials))?;
                utils::adapter_log_stream_event(PROVIDER_ID, ADAPTER_KIND, OPERATION, &event);
                if let Some(error) = utils::chat_stream_error(PROVIDER_ID, &event) {
                    Err(error)?;
                }
                let parsed = utils::parse_json_value(PROVIDER_ID, "Bedrock Anthropic stream event", event)?;
                for event in reducer.apply(parsed)? {
                    yield event;
                }
                if reducer.message_stopped {
                    break;
                }
            }
            yield reducer.finish()?;
        };
        Ok(Box::pin(stream))
    }
}

fn bedrock_anthropic_metadata(
    response_id: Option<String>,
    blocks: &[AnthropicTextBlock],
) -> Option<serde_json::Value> {
    merge_provider_metadata(
        utils::response_id_metadata(response_id),
        anthropic_thinking_metadata(blocks),
    )
}

struct AnthropicCachePosition {
    message: usize,
    block: usize,
    position: usize,
    user: bool,
}

fn anthropic_cache_eligible_block(block: &AnthropicTextBlock) -> bool {
    match block.kind.as_str() {
        "text" => block
            .text
            .as_deref()
            .is_some_and(|text| !text.trim().is_empty()),
        "image"
        | "document"
        | "tool_use"
        | "tool_result"
        | "server_tool_use"
        | "web_search_tool_result" => true,
        _ => false,
    }
}

fn add_anthropic_cache_breakpoint(
    slot: &mut Option<prompt_cache::PromptCacheControl>,
    control: &prompt_cache::PromptCacheControl,
    remaining: &mut usize,
) {
    if *remaining > 0 && slot.is_none() {
        *slot = Some(control.clone());
        *remaining -= 1;
    }
}

// Bedrock treats an explicitly supplied output_tokens_details object as a
// snapshot (including an empty object); Anthropic SSE merges its inner fields.
fn merge_bedrock_anthropic_usage(
    current: Option<AnthropicUsage>,
    update: AnthropicUsage,
) -> AnthropicUsage {
    let Some(current) = current else {
        return update;
    };

    AnthropicUsage {
        input_tokens: update.input_tokens.or(current.input_tokens),
        output_tokens: update.output_tokens.or(current.output_tokens),
        output_tokens_details: update
            .output_tokens_details
            .or(current.output_tokens_details),
        cache_creation_input_tokens: update
            .cache_creation_input_tokens
            .or(current.cache_creation_input_tokens),
        cache_read_input_tokens: update
            .cache_read_input_tokens
            .or(current.cache_read_input_tokens),
        cache_creation: merge_anthropic_cache_creation_usage(
            current.cache_creation,
            update.cache_creation,
        ),
        ..AnthropicUsage::default()
    }
}

fn bedrock_anthropic_effort_for_budget(
    model: &str,
    budget_tokens: u32,
) -> Option<agena_domain::ReasoningEffort> {
    bedrock_anthropic_model_requires_adaptive_thinking(model)
        .then(|| anthropic_budget_effort(budget_tokens))
}

fn bedrock_anthropic_display(
    model: &str,
    explicit: Option<agena_domain::ThinkingDisplay>,
) -> Option<&'static str> {
    match explicit {
        Some(agena_domain::ThinkingDisplay::Summarized) => Some("summarized"),
        Some(agena_domain::ThinkingDisplay::Omitted) => Some("omitted"),
        None => bedrock_anthropic_model_defaults_to_omitted_thinking(model).then_some("summarized"),
    }
}

fn bedrock_anthropic_model_requires_adaptive_thinking(model: &str) -> bool {
    let normalized = model.to_ascii_lowercase();
    normalized.contains("claude-fable-5")
        || normalized.contains("claude-mythos-5")
        || normalized.contains("claude-mythos-preview")
        || normalized.contains("claude-opus-4-7")
        || normalized.contains("claude-opus-4.7")
}

fn bedrock_anthropic_model_defaults_to_omitted_thinking(model: &str) -> bool {
    bedrock_anthropic_model_requires_adaptive_thinking(model)
}

fn bedrock_anthropic_model_supports_effort(model: &str) -> bool {
    AmazonBedrockAdapter::anthropic_model_uses_adaptive_thinking(model)
        || model.to_ascii_lowercase().contains("claude-opus-4-5")
        || model.to_ascii_lowercase().contains("claude-opus-4.5")
}

fn bedrock_anthropic_model_supports_max_effort(model: &str) -> bool {
    let normalized = model.to_ascii_lowercase();
    normalized.contains("claude-opus-4-6") || normalized.contains("claude-opus-4.6")
}

fn bedrock_anthropic_wire_effort(
    model: &str,
    effort: agena_domain::ReasoningEffort,
) -> &'static str {
    match effort {
        agena_domain::ReasoningEffort::Minimal | agena_domain::ReasoningEffort::Low => "low",
        agena_domain::ReasoningEffort::Medium => "medium",
        agena_domain::ReasoningEffort::High => "high",
        agena_domain::ReasoningEffort::Xhigh | agena_domain::ReasoningEffort::Max
            if bedrock_anthropic_model_supports_max_effort(model) =>
        {
            "max"
        }
        agena_domain::ReasoningEffort::Xhigh | agena_domain::ReasoningEffort::Max => "high",
    }
}

fn bedrock_anthropic_enabled_thinking(
    budget_tokens: u32,
    max_output_tokens: u32,
) -> Option<BedrockAnthropicThinkingConfig> {
    anthropic_thinking_budget(budget_tokens, max_output_tokens)
        .map(|budget_tokens| BedrockAnthropicThinkingConfig::Enabled { budget_tokens })
}

#[derive(Debug, Default)]
struct BedrockAnthropicThinkingParts {
    thinking: Option<BedrockAnthropicThinkingConfig>,
    output_config: Option<BedrockAnthropicOutputConfig>,
    anthropic_beta: Option<Vec<&'static str>>,
}

impl BedrockAnthropicThinkingParts {
    fn include_thinking(&self) -> bool {
        self.thinking
            .as_ref()
            .is_some_and(|thinking| !matches!(thinking, BedrockAnthropicThinkingConfig::Disabled))
    }

    fn set_effort(&mut self, model: &str, effort: Option<agena_domain::ReasoningEffort>) {
        let Some(effort) = effort.filter(|_| bedrock_anthropic_model_supports_effort(model)) else {
            return;
        };
        self.output_config = Some(BedrockAnthropicOutputConfig {
            effort: bedrock_anthropic_wire_effort(model, effort),
        });
        let normalized = model.to_ascii_lowercase();
        if normalized.contains("claude-opus-4-5") || normalized.contains("claude-opus-4.5") {
            self.anthropic_beta = Some(vec!["effort-2025-11-24"]);
        }
    }
}

fn bedrock_anthropic_thinking_parts(
    model: &str,
    thinking: Option<&ThinkingRequest>,
    max_output_tokens: u32,
) -> BedrockAnthropicThinkingParts {
    let Some(thinking) = thinking else {
        return BedrockAnthropicThinkingParts::default();
    };
    match thinking {
        ThinkingRequest::Disabled if bedrock_anthropic_model_requires_adaptive_thinking(model) => {
            BedrockAnthropicThinkingParts::default()
        }
        ThinkingRequest::Disabled => BedrockAnthropicThinkingParts {
            thinking: Some(BedrockAnthropicThinkingConfig::Disabled),
            ..BedrockAnthropicThinkingParts::default()
        },
        ThinkingRequest::Budget { budget_tokens } => {
            if let Some(effort) = bedrock_anthropic_effort_for_budget(model, *budget_tokens) {
                let mut parts = BedrockAnthropicThinkingParts {
                    thinking: Some(BedrockAnthropicThinkingConfig::Adaptive {
                        display: bedrock_anthropic_display(model, None),
                    }),
                    ..BedrockAnthropicThinkingParts::default()
                };
                parts.set_effort(model, Some(effort));
                parts
            } else {
                BedrockAnthropicThinkingParts {
                    thinking: bedrock_anthropic_enabled_thinking(*budget_tokens, max_output_tokens),
                    ..BedrockAnthropicThinkingParts::default()
                }
            }
        }
        ThinkingRequest::Adaptive { effort, display }
            if AmazonBedrockAdapter::anthropic_model_uses_adaptive_thinking(model) =>
        {
            let mut parts = BedrockAnthropicThinkingParts {
                thinking: Some(BedrockAnthropicThinkingConfig::Adaptive {
                    display: bedrock_anthropic_display(model, *display),
                }),
                ..BedrockAnthropicThinkingParts::default()
            };
            parts.set_effort(model, *effort);
            parts
        }
        ThinkingRequest::Adaptive { effort, .. } => {
            let mut parts = BedrockAnthropicThinkingParts {
                thinking: bedrock_anthropic_enabled_thinking(
                    anthropic_budget_for_effort(
                        effort.unwrap_or(agena_domain::ReasoningEffort::High),
                    ),
                    max_output_tokens,
                ),
                ..BedrockAnthropicThinkingParts::default()
            };
            parts.set_effort(model, *effort);
            parts
        }
        ThinkingRequest::Effort { effort }
            if AmazonBedrockAdapter::anthropic_model_uses_adaptive_thinking(model) =>
        {
            let mut parts = BedrockAnthropicThinkingParts {
                thinking: Some(BedrockAnthropicThinkingConfig::Adaptive {
                    display: bedrock_anthropic_display(model, None),
                }),
                ..BedrockAnthropicThinkingParts::default()
            };
            parts.set_effort(model, Some(*effort));
            parts
        }
        ThinkingRequest::Effort { effort } => {
            let mut parts = BedrockAnthropicThinkingParts {
                thinking: bedrock_anthropic_enabled_thinking(
                    anthropic_budget_for_effort(*effort),
                    max_output_tokens,
                ),
                ..BedrockAnthropicThinkingParts::default()
            };
            parts.set_effort(model, Some(*effort));
            parts
        }
    }
}

#[derive(Debug, Serialize)]
struct BedrockAnthropicMessagesRequest {
    anthropic_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    anthropic_beta: Option<Vec<&'static str>>,
    max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    system: Option<Vec<AnthropicTextBlock>>,
    messages: Vec<AnthropicMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<BedrockAnthropicToolDefinition>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<BedrockAnthropicThinkingConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output_config: Option<BedrockAnthropicOutputConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_k: Option<u32>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    stop_sequences: Vec<String>,
}

#[derive(Debug, Serialize)]
struct BedrockAnthropicOutputConfig {
    effort: &'static str,
}

#[derive(Debug, Serialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum BedrockAnthropicThinkingConfig {
    Disabled,
    Enabled {
        budget_tokens: u32,
    },
    Adaptive {
        #[serde(skip_serializing_if = "Option::is_none")]
        display: Option<&'static str>,
    },
}

#[derive(Debug, Serialize)]
struct BedrockAnthropicToolDefinition {
    name: String,
    description: String,
    input_schema: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    cache_control: Option<prompt_cache::PromptCacheControl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    eager_input_streaming: Option<bool>,
}

#[derive(Debug, Deserialize)]
struct BedrockAnthropicMessagesResponse {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    stop_reason: Option<String>,
    #[serde(default, deserialize_with = "deserialize_bedrock_content")]
    content: Vec<AnthropicTextBlock>,
    #[serde(default)]
    usage: Option<AnthropicUsage>,
}

// A complete Bedrock response requires a block type. AnthropicTextBlock also
// represents partial SSE starts, where that field may be absent. Keep this
// validation at Bedrock's response/persisted-input boundary while sharing every
// content field, constructor, and serialized representation.
#[derive(Deserialize)]
struct BedrockResponseContentBlock {
    #[serde(rename = "type")]
    kind: String,
    #[serde(flatten)]
    block: AnthropicTextBlock,
}

impl BedrockResponseContentBlock {
    fn into_block(self) -> AnthropicTextBlock {
        AnthropicTextBlock {
            kind: self.kind,
            ..self.block
        }
    }
}

fn deserialize_bedrock_content<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Vec<AnthropicTextBlock>, D::Error> {
    Vec::<BedrockResponseContentBlock>::deserialize(deserializer).map(|blocks| {
        blocks
            .into_iter()
            .map(BedrockResponseContentBlock::into_block)
            .collect()
    })
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum BedrockAnthropicStreamEvent {
    MessageStart {
        #[serde(default)]
        message: BedrockAnthropicStreamMessage,
    },
    ContentBlockStart {
        #[serde(default)]
        index: Option<usize>,
        #[serde(default)]
        content_block: BedrockAnthropicStreamContentBlock,
    },
    ContentBlockDelta {
        #[serde(default)]
        index: Option<usize>,
        #[serde(default)]
        delta: BedrockAnthropicStreamDelta,
    },
    ContentBlockStop {
        #[serde(default)]
        index: Option<usize>,
    },
    MessageDelta {
        #[serde(default)]
        delta: BedrockAnthropicStreamMessageDelta,
        #[serde(default)]
        usage: Option<AnthropicUsage>,
        #[serde(default)]
        message: Option<BedrockAnthropicStreamMessage>,
    },
    MessageStop {
        #[serde(default)]
        usage: Option<AnthropicUsage>,
        #[serde(default)]
        message: Option<BedrockAnthropicStreamMessage>,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize, Default)]
struct BedrockAnthropicStreamContentBlock {
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    input: Option<Value>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    signature: Option<String>,
    #[serde(default)]
    data: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct BedrockAnthropicStreamDelta {
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    thinking: Option<String>,
    #[serde(default)]
    signature: Option<String>,
    #[serde(default)]
    partial_json: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct BedrockAnthropicStreamMessageDelta {
    #[serde(default)]
    stop_reason: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
struct BedrockAnthropicStreamMessage {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    stop_reason: Option<String>,
    #[serde(default)]
    usage: Option<AnthropicUsage>,
}

pub(super) fn validate_image_sizes(items: &[AttachmentItem]) -> Result<(), ProviderError> {
    for item in items
        .iter()
        .filter(|item| item.kind == AttachmentKind::Image)
    {
        if let Some((_, data)) = wire_message::base64_with_mime_ref(item) {
            validate_image_size(data)?;
        }
    }
    Ok(())
}

fn validate_image_size(base64: &str) -> Result<(), ProviderError> {
    // The AWS limit applies to the binary image, before its base64 expansion.
    let bytes = base64.trim_end_matches('=').len().saturating_mul(3) / 4;
    if bytes > INVOKE_IMAGE_LIMIT {
        return Err(ProviderError::classified(
            PROVIDER_ID,
            agena_provider::ProviderErrorKind::InvalidRequest,
            format!("Bedrock Anthropic image exceeds the {INVOKE_IMAGE_LIMIT}-byte limit"),
            false,
        ));
    }
    Ok(())
}

fn validate_invoke_image_blocks(
    body: &BedrockAnthropicMessagesRequest,
) -> Result<(), ProviderError> {
    for block in body.messages.iter().flat_map(|message| &message.content) {
        if block.kind == "image"
            && let Some(source) = &block.source
        {
            validate_image_size(&source.data)?;
        }
        if block.kind == "tool_result"
            && let Some(media) = block.content.as_ref().and_then(Value::as_array)
        {
            for image in media.iter().filter(|part| part["type"] == "image") {
                if let Some(data) = image.pointer("/source/data").and_then(Value::as_str) {
                    validate_image_size(data)?;
                }
            }
        }
    }
    Ok(())
}

fn validate_invoke_body_size(bytes: usize) -> Result<(), ProviderError> {
    if bytes > INVOKE_BODY_LIMIT {
        return Err(ProviderError::classified(
            PROVIDER_ID,
            agena_provider::ProviderErrorKind::InvalidRequest,
            format!("Bedrock Invoke request body exceeds the {INVOKE_BODY_LIMIT}-byte limit"),
            false,
        ));
    }
    Ok(())
}

struct AnthropicStream {
    model: ModelId,
    include_thinking: bool,
    tools: NativeToolCalls,
    thinking: BTreeMap<usize, AnthropicThinkingBlockState>,
    finish_reason: Option<String>,
    usage: Option<AnthropicUsage>,
    response_id: Option<String>,
    message_stopped: bool,
}

impl AnthropicStream {
    fn new(model: ModelId, include_thinking: bool) -> Self {
        Self {
            model,
            include_thinking,
            tools: NativeToolCalls::default(),
            thinking: BTreeMap::new(),
            finish_reason: None,
            usage: None,
            response_id: None,
            message_stopped: false,
        }
    }

    fn apply(
        &mut self,
        event: BedrockAnthropicStreamEvent,
    ) -> Result<Vec<CompletionStreamEvent>, ProviderError> {
        use BedrockAnthropicStreamEvent as Event;

        let mut events = Vec::new();
        match event {
            Event::MessageStart { message } => self.update_message(Some(message), None, None),
            Event::ContentBlockStart {
                index,
                content_block,
            } => match content_block.kind.as_str() {
                "thinking" | "redacted_thinking" => {
                    let index = require_index(index)?;
                    let thinking = content_block.thinking.unwrap_or_default();
                    if self.include_thinking && !thinking.is_empty() {
                        events.push(text_event(&self.model, thinking.clone(), true));
                    }
                    let update = AnthropicThinkingBlockState {
                        kind: content_block.kind,
                        thinking,
                        signature: utils::optional_non_empty(content_block.signature),
                        data: utils::optional_non_empty(content_block.data),
                    };
                    match self.thinking.entry(index) {
                        std::collections::btree_map::Entry::Occupied(mut entry) => {
                            entry.get_mut().merge_start(update)
                        }
                        std::collections::btree_map::Entry::Vacant(entry) => {
                            entry.insert(update);
                        }
                    }
                }
                "tool_use" => {
                    let arguments = content_block
                        .input
                        .as_ref()
                        .map(json_value_to_string)
                        .filter(|value| value != "{}")
                        .unwrap_or_default();
                    events.push(self.tools.start(
                        &self.model,
                        require_index(index)?,
                        content_block.id.unwrap_or_default(),
                        content_block.name.unwrap_or_default(),
                        arguments,
                    )?);
                }
                "text" => push_text(&mut events, &self.model, content_block.text, false),
                _ => {}
            },
            Event::ContentBlockDelta { index, delta } => {
                if let Some(index) = index
                    && let Some(block) = self.thinking.get_mut(&index)
                {
                    if let Some(thinking) = delta.thinking.as_deref() {
                        block.thinking.push_str(thinking);
                    }
                    if let Some(signature) = utils::optional_non_empty(delta.signature) {
                        block.signature = Some(signature);
                    }
                }
                push_text(&mut events, &self.model, delta.text, false);
                if self.include_thinking {
                    push_text(&mut events, &self.model, delta.thinking, true);
                }
                if delta.kind.as_deref() == Some("input_json_delta")
                    && let Some(arguments) = delta.partial_json.filter(|value| !value.is_empty())
                {
                    events.push(
                        self.tools
                            .delta(&self.model, require_index(index)?, arguments)?,
                    );
                }
            }
            Event::ContentBlockStop { index } => {
                events.extend(index.and_then(|index| self.tools.stop(&self.model, index)));
            }
            Event::MessageDelta {
                delta,
                usage,
                message,
            } => {
                self.update_message(message, delta.stop_reason, usage);
            }
            Event::MessageStop { usage, message } => {
                self.update_message(message, None, usage);
                self.message_stopped = true;
            }
            Event::Other => {}
        }
        Ok(events)
    }

    fn update_message(
        &mut self,
        message: Option<BedrockAnthropicStreamMessage>,
        finish_reason: Option<String>,
        usage: Option<AnthropicUsage>,
    ) {
        let message = message.unwrap_or_default();
        if self.finish_reason.is_none() {
            self.finish_reason = utils::normalize_optional_text(finish_reason)
                .or_else(|| utils::normalize_optional_text(message.stop_reason));
        }
        if self.response_id.is_none() {
            self.response_id = utils::normalize_optional_text(message.id);
        }
        if let Some(model) = utils::normalize_optional_text(message.model) {
            self.model = ModelId::new(model);
        }
        if let Some(usage) = usage.or(message.usage) {
            self.usage = Some(merge_bedrock_anthropic_usage(self.usage.take(), usage));
        }
    }

    fn finish(self) -> Result<CompletionStreamEvent, ProviderError> {
        utils::require_terminal_stream_event(
            PROVIDER_ID,
            "Bedrock Anthropic message_stop",
            self.message_stopped,
        )?;
        self.tools.require_closed()?;
        let mut provider_metadata = utils::response_id_metadata(self.response_id);
        let thinking = self
            .thinking
            .into_values()
            .filter_map(AnthropicThinkingBlockState::into_value)
            .collect::<Vec<_>>();
        if !thinking.is_empty() {
            provider_metadata.get_or_insert_with(|| serde_json::json!({}))["anthropic_thinking_blocks"] =
                Value::Array(thinking);
        }
        Ok(CompletionStreamEvent::Completed {
            provider_id: ProviderId::new(PROVIDER_ID),
            model: self.model,
            finish_reason: CompletionFinishReason::normalize_with_tool_calls(
                bedrock_finish_reason(self.finish_reason.as_deref()),
                self.tools.seen,
            ),
            usage: self.usage.map(map_anthropic_usage),
            provider_metadata,
            end_turn: None,
        })
    }
}

fn push_text(
    events: &mut Vec<CompletionStreamEvent>,
    model: &ModelId,
    text: Option<String>,
    thinking: bool,
) {
    if let Some(text) = text.filter(|text| !text.is_empty()) {
        events.push(text_event(model, text, thinking));
    }
}

fn require_index(index: Option<usize>) -> Result<usize, ProviderError> {
    index.ok_or_else(|| {
        malformed_response("Bedrock Anthropic stream content block index is missing")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use agena_domain::ReasoningEffort;
    use serde_json::json;

    #[test]
    fn bedrock_request_keeps_wrapper_and_shared_content_wire_shapes() {
        let request = BedrockAnthropicMessagesRequest {
            anthropic_version: BEDROCK_ANTHROPIC_VERSION.into(),
            anthropic_beta: None,
            max_tokens: 2048,
            system: None,
            tools: None,
            thinking: None,
            output_config: None,
            temperature: None,
            top_p: None,
            top_k: None,
            stop_sequences: vec![],
            messages: vec![AnthropicMessage {
                role: "user".into(),
                content: vec![
                    AnthropicTextBlock::text("hello"),
                    AnthropicTextBlock::image(AnthropicBinarySource::base64("image/png", "image")),
                    AnthropicTextBlock::document(AnthropicBinarySource::base64(
                        "application/pdf",
                        "pdf",
                    )),
                    AnthropicTextBlock::tool_use("call", "tool", "[]"),
                    AnthropicTextBlock::tool_result("call", r#"{"ok":true}"#),
                ],
            }],
        };
        assert_eq!(
            serde_json::to_value(request).unwrap(),
            json!({
                "anthropic_version": "bedrock-2023-05-31", "max_tokens": 2048,
                "messages": [{"role": "user", "content": [
                    {"type": "text", "text": "hello"},
                    {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "image"}},
                    {"type": "document", "source": {"type": "base64", "media_type": "application/pdf", "data": "pdf"}},
                    {"type": "tool_use", "id": "call", "name": "tool", "input": {}},
                    {"type": "tool_result", "tool_use_id": "call", "content": r#"{"ok":true}"#}
                ]}]
            })
        );
    }

    #[test]
    fn bedrock_content_requires_type_but_preserves_empty_type_and_optional_fields() {
        for value in [
            json!({"content": [{"text": "missing type"}]}),
            json!({"content": [{"type": null}]}),
        ] {
            assert!(serde_json::from_value::<BedrockAnthropicMessagesResponse>(value).is_err());
        }
        let response: BedrockAnthropicMessagesResponse = serde_json::from_value(json!({
            "content": [{"type": "", "text": null}, {"type": "thinking", "signature": "signed"}]
        }))
        .unwrap();
        assert_eq!(response.content[0].kind, "");
        assert_eq!(
            serde_json::to_value(&response.content[0]).unwrap(),
            json!({"type": ""})
        );
        assert_eq!(
            bedrock_anthropic_metadata(Some(" response ".into()), &response.content),
            Some(json!({
                "response_id": "response", "anthropic_thinking_blocks": [
                    {"type": "thinking", "thinking": "", "signature": "signed"}
                ]
            }))
        );
    }

    #[test]
    fn bedrock_keeps_platform_specific_thinking_eligibility_and_effort_limits() {
        let disabled = bedrock_anthropic_thinking_parts(
            "claude-opus-4-7",
            Some(&ThinkingRequest::Disabled),
            32000,
        );
        assert!(disabled.thinking.is_none());
        assert!(
            agena_provider::anthropic_thinking_parts(
                "claude-opus-4-7",
                Some(&ThinkingRequest::Disabled),
                32000
            )
            .thinking
            .is_some()
        );
        let effort = bedrock_anthropic_thinking_parts(
            "claude-opus-4-7",
            Some(&ThinkingRequest::Effort {
                effort: ReasoningEffort::Max,
            }),
            32000,
        );
        assert_eq!(
            serde_json::to_value(effort.output_config).unwrap(),
            json!({"effort": "high"})
        );
        let opus45 = bedrock_anthropic_thinking_parts(
            "claude-opus-4-5",
            Some(&ThinkingRequest::Effort {
                effort: ReasoningEffort::High,
            }),
            8192,
        );
        assert_eq!(
            serde_json::to_value(opus45.thinking).unwrap(),
            json!({"type": "enabled", "budget_tokens": 8191})
        );
        assert_eq!(opus45.anthropic_beta, Some(vec!["effort-2025-11-24"]));
        assert!(bedrock_anthropic_enabled_thinking(4000, 1024).is_none());
        assert_eq!(
            serde_json::to_value(bedrock_anthropic_enabled_thinking(0, 1025)).unwrap(),
            json!({"type": "enabled", "budget_tokens": 1024})
        );
    }

    #[test]
    fn bedrock_usage_preserves_atomic_details_and_merges_cache_counters() {
        let current: AnthropicUsage = serde_json::from_value(json!({
            "output_tokens": 20, "output_tokens_details": {"thinking_tokens": 5},
            "cache_creation": {"ephemeral_1h_input_tokens": 9}
        }))
        .unwrap();
        let update: AnthropicUsage = serde_json::from_value(json!({
            "output_tokens_details": {}, "cache_creation": {"ephemeral_5m_input_tokens": 3}
        }))
        .unwrap();
        let usage = map_anthropic_usage(merge_bedrock_anthropic_usage(Some(current), update));
        assert_eq!(usage.output_tokens, 20);
        assert_eq!(usage.reasoning_tokens, 0);
        assert_eq!(usage.cache_write_tokens, 12);
        assert_eq!(usage.cache_write_1h_tokens, 9);
        assert_eq!(usage.cache_write_5m_tokens, 3);
    }

    #[test]
    fn bedrock_invoke_replays_signed_thinking_once_and_keeps_answer_as_text() {
        let request = serde_json::from_value(json!({
            "model": "anthropic.claude-3-7-sonnet-20250219-v1:0",
            "messages": [{
                "role": "assistant",
                "parts": [
                    {"type": "reasoning", "text": "visible thought"},
                    {"type": "text", "text": "answer"}
                ],
                "provider_state": {"anthropic_thinking_blocks": [
                    {"type": "thinking", "thinking": "visible thought", "signature": "sig"},
                    {"type": "redacted_thinking", "data": "AQI="}
                ]}
            }]
        }))
        .unwrap();
        let (_, body) = AmazonBedrockAdapter::build_anthropic_request(request);
        assert_eq!(
            serde_json::to_value(body).unwrap()["messages"][0]["content"],
            json!([
                {"type": "thinking", "thinking": "visible thought", "signature": "sig"},
                {"type": "redacted_thinking", "data": "AQI="},
                {"type": "text", "text": "answer", "cache_control": {"type": "ephemeral"}}
            ])
        );
    }

    #[test]
    fn bedrock_invoke_stream_finalizes_parameterless_tools_on_content_block_stop() {
        let mut reducer = AnthropicStream::new(ModelId::new("anthropic.claude"), true);
        for (event, expected) in [
            (
                json!({"type":"content_block_start","index":2,"content_block":{
                    "type":"tool_use","name":"tools_call","id":"call-id","input":{}
                }}),
                "start",
            ),
            (json!({"type":"content_block_stop","index":2}), "stop"),
        ] {
            let events = reducer
                .apply(serde_json::from_value(event).unwrap())
                .unwrap();
            match (expected, events.as_slice()) {
                (
                    "start",
                    [
                        CompletionStreamEvent::ToolCallDelta {
                            id: Some(id),
                            arguments_delta,
                            ..
                        },
                    ],
                ) => {
                    assert_eq!(id, "call-id");
                    assert!(arguments_delta.is_empty());
                }
                (
                    "stop",
                    [
                        CompletionStreamEvent::ToolCallSnapshot {
                            id: Some(id),
                            arguments_json,
                            authoritative: true,
                            ..
                        },
                    ],
                ) => {
                    assert_eq!(id, "call-id");
                    assert_eq!(arguments_json, "{}");
                }
                _ => panic!("unexpected Invoke {expected} events: {events:?}"),
            }
        }
        reducer.apply(serde_json::from_value(json!({
            "type":"message_delta", "delta":{"stop_reason":"tool_use"}, "usage":{"output_tokens":9}
        })).unwrap()).unwrap();
        reducer
            .apply(serde_json::from_value(json!({"type":"message_stop"})).unwrap())
            .unwrap();
        assert!(matches!(
            reducer.finish().unwrap(),
            CompletionStreamEvent::Completed {
                finish_reason: Some(CompletionFinishReason::ToolCalls), usage: Some(usage), ..
            } if usage.output_tokens == 9
        ));
        let error = AnthropicStream::new(ModelId::new("anthropic.claude"), true)
            .finish()
            .unwrap_err();
        assert_eq!(
            error.provider_error_kind(),
            Some(agena_provider::ProviderErrorKind::MalformedResponse)
        );
        assert!(error.retryable());
    }

    #[test]
    fn bedrock_invoke_enforces_decoded_image_and_serialized_body_limits() {
        let mut image = "AAAA".repeat(INVOKE_IMAGE_LIMIT / 3);
        assert!(validate_image_size(&image).is_ok());
        image.push_str("AA==");
        let error = validate_image_size(&image).unwrap_err();
        assert_eq!(
            error.provider_error_kind(),
            Some(agena_provider::ProviderErrorKind::InvalidRequest)
        );
        assert!(!error.retryable());
        assert!(validate_invoke_body_size(INVOKE_BODY_LIMIT).is_ok());
        let error = validate_invoke_body_size(INVOKE_BODY_LIMIT + 1).unwrap_err();
        assert_eq!(
            error.provider_error_kind(),
            Some(agena_provider::ProviderErrorKind::InvalidRequest)
        );
        assert!(!error.retryable());
    }
}
