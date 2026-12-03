use agena_domain::{ModelId, ProviderId};
use agena_provider::{
    CompletionFinishReason, CompletionRequest, CompletionResponse, CompletionStreamEvent,
    CompletionUsage, anthropic_wire_tool_name, merge_openai_chat_reasoning_details,
    openai_chat_extract_reasoning_text, openai_chat_extract_text, openai_chat_reasoning_field,
};
use agena_runtime_provider::provider::core::CompletionEventStream;
use futures_util::StreamExt;

use crate::provider::{
    chat_wire::{
        self, ChatCompletionRequest, ChatCompletionResponse, ChatFunctionDefinition, ChatMessage,
        ChatStreamOptions, ChatToolCallWire, ChatToolDefinition, ChatUsage,
    },
    sse, utils,
};

use super::{ADAPTER_KIND, AmazonBedrockAdapter, JSON_CONTENT_TYPE, PROVIDER_ID, ProviderError};

impl AmazonBedrockAdapter {
    fn chat_messages_for_request(request: &CompletionRequest) -> Vec<ChatMessage> {
        let mut messages =
            crate::provider::chat_wire::request_to_chat_messages_with_assistant_reasoning_field(
                request, None,
            );
        for message in &mut messages {
            if let Some(tool_calls) = message.tool_calls.as_mut() {
                for tool_call in tool_calls {
                    tool_call.function.name =
                        anthropic_wire_tool_name(tool_call.function.name.as_str());
                }
            }
        }
        messages
    }

    fn build_chat_request(request: &CompletionRequest, stream: bool) -> ChatCompletionRequest {
        ChatCompletionRequest {
            model: request.model.to_string(),
            messages: Self::chat_messages_for_request(request),
            tools: (!request.tool_api_functions.is_empty()).then(|| {
                request
                    .tool_api_functions
                    .iter()
                    .map(|tool| ChatToolDefinition {
                        kind: "function".to_owned(),
                        function: ChatFunctionDefinition {
                            name: anthropic_wire_tool_name(tool.name.as_str()),
                            description: tool.description.clone(),
                            parameters: tool.input_schema.clone(),
                        },
                    })
                    .collect()
            }),
            temperature: request.temperature,
            max_tokens: request.max_output_tokens,
            max_completion_tokens: None,
            cache_control: None,
            stream,
            stream_options: stream.then_some(ChatStreamOptions {
                include_usage: true,
            }),
            stop: request.stop_sequences.clone(),
            top_p: request.top_p,
            seed: None,
            response_format: None,
            reasoning_effort: None,
            verbosity: None,
            prompt_cache_key: request.prompt_cache_key.clone(),
            parallel_tool_calls: request.model_supports_parallel_tool_calls,
        }
    }

    async fn send_chat(
        &self,
        operation: &str,
        request: CompletionRequest,
        stream: bool,
    ) -> Result<reqwest::Response, ProviderError> {
        let (body, headers) = utils::prepare_request_with(move || {
            let body = utils::prepare_request_body_sync(
                &Self::build_chat_request(&request, stream),
                &request.request_override.body_patch,
            )?;
            let mut headers = vec![("content-type".to_owned(), JSON_CONTENT_TYPE.to_owned())];
            if let Some(session_affinity) = request.prompt_cache_key {
                headers.push(("x-session-affinity".to_owned(), session_affinity));
            }
            headers.extend(request.request_override.headers);
            Ok((body, headers))
        })
        .await?;

        self.send_request(
            operation,
            reqwest::Method::POST,
            Some(&body),
            headers,
            |endpoint_override| self.completions_endpoint(endpoint_override),
        )
        .await
    }

    pub(super) async fn complete_chat(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        const OPERATION: &str = "complete.chat";
        let model = request.model.clone();
        let response = self.send_chat(OPERATION, request, false).await?;
        let payload: ChatCompletionResponse =
            utils::parse_json_response_logged(PROVIDER_ID, ADAPTER_KIND, OPERATION, response)
                .await?;
        chat_wire::parse_completion_response_with_required_tool_calls(
            PROVIDER_ID,
            model.as_ref(),
            payload,
        )
    }

    pub(super) async fn complete_stream_chat(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionEventStream, ProviderError> {
        const OPERATION: &str = "complete_stream.chat";
        let model_name: ModelId = request.model.clone();
        let response = self.send_chat(OPERATION, request, true).await?;
        utils::adapter_log_http_response_open(
            PROVIDER_ID,
            ADAPTER_KIND,
            OPERATION,
            response.status(),
            response.headers(),
        );
        let mut events = sse::json_events_with_done(response);
        let provider_id = ProviderId::new(PROVIDER_ID);

        let stream = async_stream::try_stream! {
            let mut tool_stream = agena_provider::ToolStreamAccumulator::new();
            let mut saw_tool_call = false;
            let mut stream_usage: Option<CompletionUsage> = None;
            let mut stream_finish_reason: Option<String> = None;
            let mut done_seen = false;
            let mut assistant_reasoning_field_seen: Option<&'static str> = None;
            let mut reasoning_details_seen: Option<serde_json::Value> = None;
            let mut copilot_reasoning_opaque: Option<String> = None;

            while let Some(event) = events.next().await {
                let event = match event
                    .map_err(|err| utils::json_stream_error(PROVIDER_ID, err))?
                {
                    sse::JsonEventPayload::Event(event) => event,
                    sse::JsonEventPayload::Done => {
                        done_seen = true;
                        break;
                    }
                };
                utils::adapter_log_stream_event(
                    PROVIDER_ID,
                    ADAPTER_KIND,
                    "complete_stream.chat",
                    &event,
                );
                if let Some(err) = utils::chat_stream_error(PROVIDER_ID, &event) {
                    Err(err)?;
                }
                let chunk: utils::ChatStreamChunk =
                    utils::parse_json_value(PROVIDER_ID, "chat stream chunk", event)?;
                let choice = chunk.choices.first();

                let delta = choice
                    .and_then(|item| item.delta.as_ref())
                    .and_then(|delta| delta.content.as_ref())
                    .map(openai_chat_extract_text)
                    .or_else(|| choice.and_then(|item| item.text.clone()))
                    .unwrap_or_default();

                if !delta.is_empty() {
                    yield CompletionStreamEvent::TextDelta {
                        provider_id: provider_id.clone(),
                        model: model_name.clone(),
                        delta,
                    };
                }

                let response_delta = choice.and_then(|item| item.delta.as_ref());
                if let Some(delta) = response_delta {
                    if assistant_reasoning_field_seen.is_none() {
                        assistant_reasoning_field_seen =
                            openai_chat_reasoning_field(
                                delta.reasoning_content.as_ref(),
                                delta.reasoning_details.as_ref(),
                            );
                    }
                    if let Some(details) = delta.reasoning_details.as_ref() {
                        merge_openai_chat_reasoning_details(
                            &mut reasoning_details_seen,
                            details,
                        );
                    }
                    if let Some(opaque) = delta
                        .reasoning_opaque
                        .as_deref()
                        .filter(|value| !value.trim().is_empty())
                    {
                        if copilot_reasoning_opaque
                            .as_deref()
                            .is_some_and(|current| current != opaque)
                        {
                            Err(ProviderError::Provider(format!(
                                "{PROVIDER_ID} returned multiple reasoning_opaque values in one response"
                            )))?;
                        }
                        copilot_reasoning_opaque = Some(opaque.to_owned());
                    }
                }
                let reasoning_delta = response_delta
                    .and_then(|delta| {
                        openai_chat_extract_reasoning_text(
                            delta.reasoning_content.as_ref(),
                            delta.reasoning_details.as_ref(),
                            delta.reasoning_text.as_ref(),
                        )
                    })
                    .unwrap_or_default();
                if !reasoning_delta.is_empty() {
                    yield CompletionStreamEvent::ThinkingDelta {
                        provider_id: provider_id.clone(),
                        model: model_name.clone(),
                        delta: reasoning_delta,
                    };
                }

                let tool_deltas = choice
                    .and_then(|item| item.delta.as_ref())
                    .and_then(|delta| delta.tool_calls.clone())
                    .unwrap_or_default();

                for raw_tool in tool_deltas {
                    saw_tool_call = true;
                    let tool = utils::parse_json_value::<ChatToolCallWire>(
                        PROVIDER_ID,
                        "chat stream tool_call delta",
                        raw_tool,
                    )?;
                    // Route through the shared accumulator so a call whose
                    // index/id varies across chunks stays on one stream key,
                    // instead of splitting into two tool calls (and losing
                    // arguments). This mirrors the OpenAI chat adapter.
                    let input = crate::provider::openai::chat_tool_stream_input(
                        PROVIDER_ID,
                        tool,
                    )?;
                    for update in tool_stream.ingest(PROVIDER_ID, input)? {
                        yield crate::provider::openai::completion_event_from_tool_stream_update(
                            &provider_id,
                            &model_name,
                            update,
                        );
                    }
                }

                if let Some(raw_usage) = chunk.usage {
                    let usage = utils::parse_json_value::<ChatUsage>(
                        PROVIDER_ID,
                        "chat stream usage",
                        raw_usage,
                    )?;
                    stream_usage = Some(
                        crate::provider::chat_wire::chat_usage_to_completion(usage),
                    );
                }

                let finish_reason = utils::normalize_optional_text(
                    choice
                        .and_then(|item| item.finish_reason.as_deref())
                        .map(ToOwned::to_owned),
                )
                    .filter(|value| !value.eq_ignore_ascii_case("null"));

                if stream_finish_reason.is_none() {
                    stream_finish_reason = finish_reason;
                }
            }

            utils::require_terminal_stream_event(
                PROVIDER_ID,
                "bedrock chat completions",
                stream_finish_reason.is_some(),
            )?;
            utils::require_terminal_stream_event(
                PROVIDER_ID,
                "bedrock chat completions [DONE]",
                done_seen,
            )?;
            yield CompletionStreamEvent::Completed {
                provider_id,
                model: model_name.clone(),
                finish_reason: CompletionFinishReason::normalize_with_tool_calls(
                    CompletionFinishReason::from_provider(stream_finish_reason.as_deref()),
                    saw_tool_call,
                ),
                usage: stream_usage,
                provider_metadata: utils::provider_metadata_with_chat_reasoning_state(
                    None,
                    assistant_reasoning_field_seen,
                    reasoning_details_seen,
                    copilot_reasoning_opaque,
                ),
                end_turn: None,
            };
        };

        Ok(Box::pin(stream))
    }
}
