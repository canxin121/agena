use agena_provider::{
    CompletionFinishReason, CompletionStreamEvent, CompletionUsage, ProviderHostedWebSearchConfig,
    ProviderNativeToolFreshness, ProviderNativeToolRoute, merge_openai_chat_reasoning_details,
    openai_chat_extract_reasoning_text, openai_chat_extract_text, openai_chat_reasoning_field,
};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::openai_setup::OpenAiEndpoint;
use super::openai_stream::{charge_json, charge_stream, new_stream_budget};
use super::{
    CHAT_COMPLETIONS_ADAPTER_KIND, ChatCompletionRequest, ChatStreamOptions, CompletionRequest,
    CompletionResponse, ModelId, OpenAiChatCompletionResponse, OpenAiResponsesBackend,
    OpenAiResponsesToolPlan, OpenAiTransport, OpenAiUsage, ProviderError, ProviderId,
    ProviderNativeToolKind, RequestHeaderContext, Stream, ToolStreamAccumulator,
    chat_tool_stream_input, chat_wire, completion_event_from_tool_stream_update,
    finish_reason_with_refusal, malformed_response, metadata_with_annotations, prompt_cache,
    responses_wire_tool_name, sse, utils,
};

#[derive(Serialize)]
struct OpenAiChatRequest {
    #[serde(flatten)]
    completion: ChatCompletionRequest,
    #[serde(skip_serializing_if = "Option::is_none")]
    web_search_options: Option<Value>,
}

#[derive(Deserialize)]
struct OpenAiChatStreamChunk {
    #[serde(default)]
    choices: Vec<OpenAiChatStreamChoice>,
    usage: Option<chat_wire::ChatUsage>,
    model: Option<String>,
    error: Option<Value>,
    #[serde(rename = "type")]
    kind: Option<String>,
    code: Option<Value>,
    param: Option<String>,
    message: Option<String>,
    status: Option<Value>,
    should_retry: Option<Value>,
}

#[derive(Deserialize)]
struct OpenAiChatStreamChoice {
    index: Option<usize>,
    delta: Option<chat_wire::ChatDeltaOrMessage>,
    text: Option<String>,
    finish_reason: Option<String>,
}

pub(super) fn is_model_or_variant(model: &str, prefix: &str) -> bool {
    model.to_ascii_lowercase().split(['/', ':']).any(|segment| {
        segment == prefix
            || segment
                .strip_prefix(prefix)
                .is_some_and(|suffix| suffix.starts_with('-'))
    })
}

pub(super) fn image_output_format(tool: &Value) -> Option<&str> {
    tool.get("output_format").and_then(Value::as_str)
}

pub(super) fn requests_stop_sequences(request: &CompletionRequest) -> bool {
    !request.stop_sequences.is_empty() || request.request_override.body_patch.contains_key("stop")
}

fn native_tool_routes(
    request: &CompletionRequest,
) -> impl Iterator<Item = (ProviderNativeToolKind, ProviderNativeToolRoute)> {
    ProviderNativeToolKind::ALL.into_iter().filter_map(|tool| {
        let route = request.provider_native_tools.routes.route_for(tool)?;
        (route != ProviderNativeToolRoute::Disabled).then_some((tool, route))
    })
}

fn web_search_options(
    config: &ProviderHostedWebSearchConfig,
    chat: bool,
) -> Result<Map<String, Value>, ProviderError> {
    let mut options = Map::new();
    if let Some(size) = &config.search_context_size {
        options.insert("search_context_size".to_owned(), size.clone().into());
    }
    if !config.user_location.is_empty() {
        let location = serde_json::to_value(&config.user_location)?;
        let location = if chat {
            json!({ "type": "approximate", "approximate": location })
        } else {
            let Value::Object(mut location) = location else {
                return Err(ProviderError::Internal(
                    "OpenAI search location must be an object".into(),
                ));
            };
            location.insert("type".to_owned(), "approximate".into());
            Value::Object(location)
        };
        options.insert("user_location".to_owned(), location);
    }
    Ok(options)
}

impl OpenAiTransport {
    pub(super) fn image_generation_tool_definition(
        config: &agena_provider::ProviderHostedImageGenerationConfig,
    ) -> Result<serde_json::Value, ProviderError> {
        let mut map = serde_json::Map::new();
        map.insert(
            "type".to_owned(),
            serde_json::Value::String("image_generation".to_owned()),
        );
        map.insert(
            "output_format".to_owned(),
            serde_json::Value::String("png".to_owned()),
        );
        if let Some(background) = config.background.as_ref() {
            map.insert(
                "background".to_owned(),
                serde_json::Value::String(background.clone()),
            );
        }
        if let Some(size) = config.size.as_ref() {
            map.insert("size".to_owned(), serde_json::Value::String(size.clone()));
        }
        if let Some(quality) = config.quality.as_ref() {
            map.insert(
                "quality".to_owned(),
                serde_json::Value::String(quality.clone()),
            );
        }
        if let Some(moderation) = config.moderation.as_ref() {
            map.insert(
                "moderation".to_owned(),
                serde_json::Value::String(moderation.clone()),
            );
        }
        Self::merge_tool_provider_options(
            &mut map,
            config.provider_options.as_ref(),
            "image_generation",
        )?;
        Ok(serde_json::Value::Object(map))
    }

    pub(super) fn validate_chat_native_tools(
        &self,
        request: &CompletionRequest,
    ) -> Result<(), ProviderError> {
        for (kind, route) in native_tool_routes(request) {
            if self.rules.supports_hosted_tools == Some(false)
                || !is_model_or_variant(request.model.as_ref(), "gpt-5-search-api")
                || kind != ProviderNativeToolKind::WebSearch
                || route != ProviderNativeToolRoute::ProviderHosted
            {
                return Err(ProviderError::Config(format!(
                    "provider `{}` model `{}` does not support `{}` on Chat Completions; select the `openai_responses` adapter",
                    self.id,
                    request.model,
                    kind.config_key(),
                )));
            }
            let config = &request.provider_native_tools.hosted.web_search;
            if config.max_results.is_some()
                || !config.allowed_domains.is_empty()
                || !config.blocked_domains.is_empty()
                || matches!(
                    config.freshness,
                    Some(ProviderNativeToolFreshness::Cached | ProviderNativeToolFreshness::Live)
                )
            {
                return Err(ProviderError::Config(
                    "OpenAI Chat web search supports search_context_size and user_location; the configured search filters or freshness require Responses".into(),
                ));
            }
            Self::validate_tool_provider_options(config.provider_options.as_ref(), "web_search")?;
        }
        Ok(())
    }

    fn prepare_chat_request(
        &self,
        request: &CompletionRequest,
        stream: bool,
    ) -> Result<(utils::PreparedJsonBody, Option<&'static str>, bool), ProviderError> {
        self.validate_chat_native_tools(request)?;
        let model = request.model.as_ref();
        let mut request_override = request.request_override.clone();
        if request_override
            .body_patch
            .get("n")
            .is_some_and(|n| !n.is_null() && n.as_u64() != Some(1))
        {
            return Err(ProviderError::Config(
                "OpenAI Chat Completions requires n=1".into(),
            ));
        }
        if requests_stop_sequences(request)
            && (is_model_or_variant(model, "o3") || is_model_or_variant(model, "o4-mini"))
        {
            return Err(ProviderError::Config(format!(
                "OpenAI Chat model `{model}` does not support stop sequences"
            )));
        }
        let valid_stop = |stop: &Value| match stop {
            Value::Null => true,
            Value::String(stop) => !stop.is_empty(),
            Value::Array(stops) => {
                stops.len() <= 4
                    && stops
                        .iter()
                        .all(|stop| stop.as_str().is_some_and(|stop| !stop.is_empty()))
            }
            _ => false,
        };
        if request_override.body_patch.get("stop").map_or_else(
            || {
                request.stop_sequences.len() > 4
                    || request.stop_sequences.iter().any(String::is_empty)
            },
            |stop| !valid_stop(stop),
        ) {
            return Err(ProviderError::Config(
                "OpenAI Chat stop must contain at most four nonempty sequences".into(),
            ));
        }
        let assistant_reasoning_field = self.assistant_reasoning_field_for_model(&request.model);
        self.apply_dashscope_reasoning_overrides(
            &request.model,
            request.thinking.as_ref(),
            &mut request_override,
        );
        let stream = stream || self.force_stream();
        let stream_usage_requested = stream && self.supports_chat_stream_usage();
        let official_openai_chat = self.is_official_openai_endpoint();

        let search_options = if is_model_or_variant(model, "gpt-5-search-api") {
            let config = &request.provider_native_tools.hosted.web_search;
            let mut options = web_search_options(config, true)?;
            Self::merge_tool_provider_options(
                &mut options,
                config.provider_options.as_ref(),
                "web_search",
            )?;
            Some(Value::Object(options))
        } else {
            None
        };
        let body = OpenAiChatRequest {
            completion: ChatCompletionRequest {
                model: model.to_owned(),
                messages: self.chat_messages_for_request(request, assistant_reasoning_field),
                tools: self.chat_tools_for_request(request),
                temperature: request.temperature,
                max_tokens: if official_openai_chat {
                    None
                } else {
                    request.max_output_tokens
                },
                max_completion_tokens: if official_openai_chat {
                    request.max_output_tokens
                } else {
                    None
                },
                cache_control: self
                    .supports_top_level_prompt_cache()
                    .then(prompt_cache::PromptCacheControl::ephemeral),
                prompt_cache_key: self
                    .supports_chat_prompt_cache_key()
                    .then(|| request.prompt_cache_key.clone())
                    .flatten(),
                parallel_tool_calls: request.model_supports_parallel_tool_calls,
                stream,
                stream_options: stream_usage_requested.then_some(ChatStreamOptions {
                    include_usage: true,
                }),
                stop: request.stop_sequences.clone(),
                top_p: request.top_p,
                seed: request.seed,
                response_format: chat_wire::map_response_format(request.response_format.as_ref()),
                reasoning_effort: chat_wire::reasoning_effort(request.thinking.as_ref(), model),
                verbosity: request.verbosity.clone(),
            },
            web_search_options: search_options,
        };
        let body = self.prepare_body(&body, &request_override.body_patch)?;
        let include_usage = body
            .pointer("/stream_options/include_usage")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        Ok((body, assistant_reasoning_field, include_usage))
    }

    async fn send_chat_request(
        &self,
        request: &CompletionRequest,
        body: &utils::PreparedJsonBody,
        operation: &str,
        stream: bool,
    ) -> Result<reqwest::Response, ProviderError> {
        let affinity = self
            .uses_chat_compatible_request_fields()
            .then_some(request.prompt_cache_key.as_deref())
            .flatten();
        let (response, _) = self
            .send_openai_request(
                CHAT_COMPLETIONS_ADAPTER_KIND,
                operation,
                OpenAiEndpoint::Chat,
                Some(body),
                RequestHeaderContext::from_chat_request(request, affinity, self.profile),
                stream,
            )
            .await?;
        Ok(response)
    }

    pub(super) async fn complete_with_chat_api(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        let adapter = self.clone();
        let (request, body, assistant_reasoning_field) = utils::prepare_request_with(move || {
            let (body, field, _) = adapter.prepare_chat_request(&request, false)?;
            Ok((request, body, field))
        })
        .await?;
        let operation = "complete.chat";
        let response = self
            .send_chat_request(&request, &body, operation, false)
            .await?;
        let payload: OpenAiChatCompletionResponse = utils::parse_json_response_logged(
            self.id.as_str(),
            CHAT_COMPLETIONS_ADAPTER_KIND,
            operation,
            response,
        )
        .await?;
        let mut payload = Self::unwrap_chat_completion_response(payload);
        if payload.choices.len() > 1 {
            return Err(malformed_response(
                &self.id,
                "OpenAI Chat returned multiple choices",
            ));
        }
        let mut refusal = None;
        let mut annotations = Vec::new();
        let mut response_reasoning_field = assistant_reasoning_field;
        if let Some(choice) = payload.choices.first_mut()
            && let Some(message) = choice.message.as_mut().or(choice.delta.as_mut())
        {
            refusal = utils::optional_non_empty(message.refusal.take());
            annotations = message.annotations.take().unwrap_or_default();
            response_reasoning_field =
                agena_provider::openai_chat_reasoning_field_from_delta(message)
                    .or(assistant_reasoning_field);
            if refusal.is_some()
                && matches!(
                    CompletionFinishReason::from_provider(choice.finish_reason.as_deref()),
                    None | Some(CompletionFinishReason::Stop),
                )
            {
                choice.finish_reason = Some("refusal".to_owned());
            }
        }
        let mut parsed =
            chat_wire::parse_completion_response(&self.id, request.model.as_ref(), payload)?;
        if let Some(refusal) = refusal
            && refusal != parsed.text
        {
            parsed.text.push_str(&refusal);
        }
        parsed.provider_metadata = metadata_with_annotations(
            utils::provider_metadata_with_chat_reasoning_state(
                parsed.provider_metadata.take(),
                response_reasoning_field,
                None,
                None,
            ),
            annotations,
        );
        Ok(parsed)
    }

    pub(super) async fn complete_stream_with_chat_api(
        &self,
        request: CompletionRequest,
    ) -> Result<
        std::pin::Pin<Box<dyn Stream<Item = Result<CompletionStreamEvent, ProviderError>> + Send>>,
        ProviderError,
    > {
        let adapter = self.clone();
        let (request, body, assistant_reasoning_field, stream_usage_requested) =
            utils::prepare_request_with(move || {
                let (body, field, usage) = adapter.prepare_chat_request(&request, true)?;
                Ok((request, body, field, usage))
            })
            .await?;
        let operation = "complete_stream.chat";
        let response = self
            .send_chat_request(&request, &body, operation, true)
            .await?;
        if !response.status().is_success() {
            return Err(utils::http_status_error_from_response_logged(
                &self.id,
                CHAT_COMPLETIONS_ADAPTER_KIND,
                operation,
                response,
            )
            .await);
        }
        utils::adapter_log_http_response_open(
            &self.id,
            CHAT_COMPLETIONS_ADAPTER_KIND,
            operation,
            response.status(),
            response.headers(),
        );

        let provider_name = self.id.clone();
        let framing = if self.is_official_openai_endpoint() {
            sse::SseFraming::Standard
        } else {
            sse::SseFraming::ImplicitJsonBoundaries
        };
        let mut events = sse::typed_json_events_with(
            response,
            Some(sse::StreamTrace {
                provider_id: provider_name.clone(),
                adapter_kind: CHAT_COMPLETIONS_ADAPTER_KIND.to_owned(),
                operation: operation.to_owned(),
            }),
            framing,
            |_, data| serde_json::from_slice::<OpenAiChatStreamChunk>(data),
        );
        let provider_id = ProviderId::new(&provider_name);
        let model_name = request.model;

        let stream = async_stream::try_stream! {
            let mut budget = new_stream_budget();
            let mut tool_stream = ToolStreamAccumulator::new();
            let mut stream_usage = None;
            let mut stream_finish_reason = None;
            let mut assistant_reasoning_field_seen = None;
            let mut reasoning_details_seen = None;
            let mut copilot_reasoning_opaque: Option<String> = None;
            let mut annotations_seen = Vec::new();
            let mut refusal_seen = false;
            let mut response_model = None;
            let mut done_seen = false;

            while let Some(frame) = events.next().await {
                let chunk = match frame.map_err(|error| utils::json_stream_error(&provider_name, error))?.data {
                    sse::JsonEventPayload::Event(chunk) => chunk,
                    sse::JsonEventPayload::Done => {
                        done_seen = true;
                        break;
                    }
                };
                if (chunk.error.is_some() || matches!(chunk.kind.as_deref(), Some("error" | "response.failed")))
                    && let Some(error) = utils::chat_stream_error(&provider_name, &json!({
                        "type": chunk.kind, "error": chunk.error, "code": chunk.code, "param": chunk.param,
                        "message": chunk.message, "status": chunk.status, "should_retry": chunk.should_retry,
                    }))
                {
                    Err(error)?;
                }
                if chunk.choices.len() > 1 {
                    Err(malformed_response(&provider_name, "OpenAI Chat returned multiple choices"))?;
                }
                if let Some(model) = chunk.model.and_then(|model| ModelId::try_new(model).ok()) {
                    response_model = Some(model);
                }
                if let Some(usage) = chunk.usage {
                    stream_usage = Some(chat_wire::chat_usage_to_completion(usage));
                }
                let Some(choice) = chunk.choices.into_iter().next() else { continue };
                if choice.index.is_some_and(|index| index != 0) {
                    Err(malformed_response(&provider_name, "OpenAI Chat returned a nonzero choice index"))?;
                }
                if stream_finish_reason.is_none() {
                    stream_finish_reason = utils::normalize_optional_text(choice.finish_reason)
                        .filter(|reason| !reason.eq_ignore_ascii_case("null"));
                }

                let text = choice.delta.as_ref().and_then(|delta| delta.content.as_ref())
                    .map(openai_chat_extract_text).or(choice.text).unwrap_or_default();
                let refusal = choice.delta.as_ref().and_then(|delta| delta.refusal.as_ref())
                    .filter(|refusal| !refusal.is_empty());
                refusal_seen |= refusal.is_some();
                let text = if let Some(refusal) = refusal && refusal != &text {
                    text + refusal
                } else {
                    text
                };
                if !text.is_empty() {
                    yield CompletionStreamEvent::TextDelta {
                        provider_id: provider_id.clone(), model: model_name.clone(), delta: text,
                    };
                }
                let Some(delta) = choice.delta else { continue };
                if assistant_reasoning_field_seen.is_none() {
                    assistant_reasoning_field_seen = openai_chat_reasoning_field(
                        delta.reasoning_content.as_ref(), delta.reasoning_details.as_ref(),
                    );
                }
                if let Some(details) = &delta.reasoning_details {
                    charge_json(&provider_name, &mut budget, details)?;
                    merge_openai_chat_reasoning_details(&mut reasoning_details_seen, details);
                }
                if let Some(opaque) = delta.reasoning_opaque.filter(|value| !value.trim().is_empty()) {
                    if copilot_reasoning_opaque.as_ref().is_some_and(|current| current != &opaque) {
                        Err(malformed_response(&provider_name, "OpenAI Chat returned multiple Copilot reasoning_opaque values"))?;
                    }
                    charge_stream(&provider_name, &mut budget, opaque.len())?;
                    copilot_reasoning_opaque = Some(opaque);
                }
                for annotation in delta.annotations.into_iter().flatten() {
                    charge_json(&provider_name, &mut budget, &annotation)?;
                    annotations_seen.push(annotation);
                }
                if let Some(reasoning) = openai_chat_extract_reasoning_text(
                    delta.reasoning_content.as_ref(), delta.reasoning_details.as_ref(), delta.reasoning_text.as_ref(),
                ) && !reasoning.is_empty() {
                    charge_stream(&provider_name, &mut budget, reasoning.len())?;
                    yield CompletionStreamEvent::ThinkingDelta {
                        provider_id: provider_id.clone(), model: model_name.clone(), delta: reasoning,
                    };
                }

                for tool in delta.tool_calls.into_iter().flatten() {
                    let input = chat_tool_stream_input(&provider_name, tool)?;
                    let bytes = input.stream_key_candidates.iter().map(|key| key.as_ref().len()).sum::<usize>()
                        + input.name.as_ref().map_or(0, String::len)
                        + input.arguments.as_ref().map_or(0, String::len);
                    charge_stream(&provider_name, &mut budget, bytes)?;
                    for update in tool_stream.ingest(&provider_name, input)? {
                        yield completion_event_from_tool_stream_update(&provider_id, &model_name, update);
                    }
                }
            }
            utils::require_terminal_stream_event(&provider_name, "chat completions", stream_finish_reason.is_some())?;
            if stream_usage_requested {
                utils::require_terminal_stream_event(&provider_name, "chat completions [DONE]", done_seen)?;
            }
            let finish_reason = finish_reason_with_refusal(
                CompletionFinishReason::from_provider(stream_finish_reason.as_deref()),
                refusal_seen,
                tool_stream.calls().next().is_some(),
            );
            yield CompletionStreamEvent::Completed {
                provider_id,
                model: response_model.unwrap_or(model_name),
                finish_reason, usage: stream_usage,
                provider_metadata: metadata_with_annotations(
                    utils::provider_metadata_with_chat_reasoning_state(
                        None, assistant_reasoning_field_seen.or(assistant_reasoning_field),
                        reasoning_details_seen, copilot_reasoning_opaque,
                    ),
                    annotations_seen,
                ),
                end_turn: None,
            };
        };
        Ok(Box::pin(stream))
    }

    pub(super) fn map_usage(usage: Option<OpenAiUsage>) -> Option<CompletionUsage> {
        usage.map(agena_provider::openai_responses_usage_to_completion)
    }

    fn validate_tool_provider_options(
        extra: Option<&Value>,
        tool_label: &str,
    ) -> Result<(), ProviderError> {
        if extra.is_some_and(|extra| !extra.is_object()) {
            return Err(ProviderError::Config(format!(
                "OpenAI hosted tool `{tool_label}` provider_options must be a JSON object"
            )));
        }
        Ok(())
    }

    fn merge_tool_provider_options(
        map: &mut Map<String, Value>,
        extra: Option<&Value>,
        tool_label: &str,
    ) -> Result<(), ProviderError> {
        Self::validate_tool_provider_options(extra, tool_label)?;
        if let Some(extra) = extra.and_then(Value::as_object) {
            map.extend(extra.clone());
        }
        Ok(())
    }

    pub(super) fn validate_responses_native_tools(
        &self,
        request: &CompletionRequest,
    ) -> Result<(), ProviderError> {
        let hosted = &request.provider_native_tools.hosted;
        for (kind, route) in native_tool_routes(request) {
            let name = kind.config_key();
            if self.rules.supports_hosted_tools == Some(false) {
                return Err(ProviderError::Config(format!(
                    "The Responses dialect disables hosted tool {name}"
                )));
            }
            if route != ProviderNativeToolRoute::ProviderHosted {
                return Err(ProviderError::Config(format!(
                    "OpenAI native tool `{name}` requires a provider_hosted route"
                )));
            }
            if self.backend == OpenAiResponsesBackend::ChatgptCodex
                && matches!(
                    kind,
                    ProviderNativeToolKind::FileSearch | ProviderNativeToolKind::CodeExecution
                )
            {
                return Err(ProviderError::Config(format!(
                    "ChatGPT Codex does not support the OpenAI hosted tool `{name}`"
                )));
            }
            let options = match kind {
                ProviderNativeToolKind::WebSearch => {
                    if hosted.web_search.max_results.is_some() {
                        return Err(ProviderError::Config(
                            "OpenAI web_search does not support hosted.web_search.max_results"
                                .into(),
                        ));
                    }
                    hosted.web_search.provider_options.as_ref()
                }
                ProviderNativeToolKind::FileSearch => {
                    let search = &hosted.file_search;
                    let valid_ids = search
                        .provider_options
                        .as_ref()
                        .and_then(|options| options.get("vector_store_ids"))
                        .map_or_else(
                            || {
                                !search.vector_store_ids.is_empty()
                                    && search
                                        .vector_store_ids
                                        .iter()
                                        .all(|id| !id.trim().is_empty())
                            },
                            |ids| {
                                ids.as_array().is_some_and(|ids| {
                                    !ids.is_empty()
                                        && ids.iter().all(|id| {
                                            id.as_str().is_some_and(|id| !id.trim().is_empty())
                                        })
                                })
                            },
                        );
                    if !valid_ids {
                        return Err(ProviderError::Config(
                            "OpenAI file_search requires nonempty vector_store_ids".into(),
                        ));
                    }
                    search.provider_options.as_ref()
                }
                ProviderNativeToolKind::CodeExecution => {
                    let container = &hosted.code_execution.container;
                    if let Some(id) = &container.id {
                        if id.trim().is_empty()
                            || container.kind.is_some()
                            || container.memory_limit.is_some()
                            || !container.file_ids.is_empty()
                        {
                            return Err(ProviderError::Config(
                                "OpenAI code_execution container.id must be nonempty and cannot be combined with container.type, memory_limit, or file_ids".into(),
                            ));
                        }
                    } else if container.kind.as_deref().is_some_and(|kind| kind != "auto") {
                        return Err(ProviderError::Config(
                            "OpenAI code_execution only supports container type auto when no container ID is supplied".into(),
                        ));
                    }
                    let options = hosted.code_execution.provider_options.as_ref();
                    if let Some(container) = options.and_then(|options| options.get("container"))
                        && !(container.as_str().is_some_and(|id| !id.trim().is_empty())
                            || container.get("type").and_then(Value::as_str) == Some("auto"))
                    {
                        return Err(ProviderError::Config(
                            "OpenAI code_execution requires a container ID or an auto container"
                                .into(),
                        ));
                    }
                    options
                }
                ProviderNativeToolKind::ImageGeneration => {
                    hosted.image_generation.provider_options.as_ref()
                }
                _ => {
                    return Err(ProviderError::Config(format!(
                        "OpenAI Responses does not support the hosted tool `{name}`"
                    )));
                }
            };
            Self::validate_tool_provider_options(options, name)?;
        }
        Ok(())
    }

    pub(super) fn responses_tool_plan(
        &self,
        request: &CompletionRequest,
    ) -> Result<OpenAiResponsesToolPlan, ProviderError> {
        self.validate_responses_native_tools(request)?;
        let mut tools = Vec::new();
        let mut include = Vec::new();
        for tool in &request.tool_api_functions {
            let name = responses_wire_tool_name(&tool.name)?;
            tools.push(json!({
                "type": "function",
                "name": name,
                "description": tool.description,
                "parameters": tool.input_schema,
            }));
        }

        let hosted = &request.provider_native_tools.hosted;
        for (kind, _) in native_tool_routes(request) {
            let (mut tool, options) = match kind {
                ProviderNativeToolKind::WebSearch => {
                    let config = &hosted.web_search;
                    let mut tool = web_search_options(config, false)?;
                    tool.insert("type".to_owned(), "web_search".into());
                    match config.freshness {
                        Some(ProviderNativeToolFreshness::Cached) => {
                            tool.insert("external_web_access".to_owned(), false.into());
                        }
                        Some(ProviderNativeToolFreshness::Live) => {
                            tool.insert("external_web_access".to_owned(), true.into());
                        }
                        _ => {}
                    }
                    if !config.allowed_domains.is_empty() || !config.blocked_domains.is_empty() {
                        let mut filters = Map::new();
                        if !config.allowed_domains.is_empty() {
                            filters.insert(
                                "allowed_domains".to_owned(),
                                json!(config.allowed_domains),
                            );
                        }
                        if !config.blocked_domains.is_empty() {
                            filters.insert(
                                "blocked_domains".to_owned(),
                                json!(config.blocked_domains),
                            );
                        }
                        tool.insert("filters".to_owned(), Value::Object(filters));
                    }
                    include.push("web_search_call.action.sources".to_owned());
                    (tool, config.provider_options.as_ref())
                }
                ProviderNativeToolKind::FileSearch => {
                    let config = &hosted.file_search;
                    let mut tool = Map::from_iter([
                        ("type".to_owned(), "file_search".into()),
                        (
                            "vector_store_ids".to_owned(),
                            json!(config.vector_store_ids),
                        ),
                    ]);
                    if let Some(max_results) = config.max_results {
                        tool.insert("max_num_results".to_owned(), max_results.into());
                    }
                    if config.include_results.unwrap_or(false) {
                        include.push("file_search_call.results".to_owned());
                    }
                    (tool, config.provider_options.as_ref())
                }
                ProviderNativeToolKind::CodeExecution => {
                    let config = &hosted.code_execution;
                    let container = match config.container.id.as_ref() {
                        Some(id) => Value::String(id.clone()),
                        None => {
                            let mut fields = Map::from_iter([("type".to_owned(), "auto".into())]);
                            if let Some(memory_limit) = &config.container.memory_limit {
                                fields
                                    .insert("memory_limit".to_owned(), memory_limit.clone().into());
                            }
                            if !config.container.file_ids.is_empty() {
                                fields.insert(
                                    "file_ids".to_owned(),
                                    json!(config.container.file_ids),
                                );
                            }
                            Value::Object(fields)
                        }
                    };
                    include.push("code_interpreter_call.outputs".to_owned());
                    (
                        Map::from_iter([
                            ("type".to_owned(), "code_interpreter".into()),
                            ("container".to_owned(), container),
                        ]),
                        config.provider_options.as_ref(),
                    )
                }
                ProviderNativeToolKind::ImageGeneration => {
                    tools.push(Self::image_generation_tool_definition(
                        &hosted.image_generation,
                    )?);
                    continue;
                }
                _ => continue, // The bindings were validated before projection.
            };
            Self::merge_tool_provider_options(&mut tool, options, kind.config_key())?;
            tools.push(Value::Object(tool));
        }
        Ok(OpenAiResponsesToolPlan { tools, include })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::openai::{
        CapabilityFamily, OpenAiChatCompletionsAdapter, OpenAiChatCompletionsAdapterOptions,
        OpenAiResponsesAdapter, OpenAiResponsesAdapterOptions,
    };

    fn transport(backend: OpenAiResponsesBackend) -> OpenAiResponsesAdapter {
        OpenAiResponsesAdapter::new_managed_with_options(
            "fixture",
            reqwest::Client::new(),
            crate::test_support::api_key("token"),
            "https://api.openai.com/v1",
            "gpt-6.2",
            OpenAiResponsesAdapterOptions {
                backend,
                ..Default::default()
            },
        )
    }

    fn request(model: &str) -> CompletionRequest {
        serde_json::from_value(json!({
            "model": model, "system": "Stable instructions",
            "messages": [{"role":"user","parts":[{"type":"text","text":"Example"}]}],
        }))
        .unwrap()
    }

    #[test]
    fn responses_carries_plaintext_reasoning_only_on_compatible_tool_turns() {
        let reasoning =
            json!({"type":"reasoning","content":[{"type":"reasoning_text","text":"check both"}]});
        let mut input: CompletionRequest = serde_json::from_value(json!({"model":"deepseek-r1","messages":[
            {"role":"user","parts":[{"type":"text","text":"Check both sources."}]},
            {"role":"assistant","parts":[{"type":"tool_call","id":"call_first","function":"tools_call","arguments_json":"{}"}],
                "provider_state":{"assistant_reasoning_field":"reasoning_content","openai_reasoning_items":[reasoning]}},
            {"role":"tool","parts":[{"type":"tool_result","tool_call_id":"call_first","function":"tools_call","output_json":"{}"}]},
            {"role":"assistant","parts":[{"type":"tool_call","id":"call_second","function":"tools_call","arguments_json":"{}"}]},
            {"role":"tool","parts":[{"type":"tool_result","tool_call_id":"call_second","function":"tools_call","output_json":"{}"}]},
        ]})).unwrap();
        let adapter = |base, backend| {
            OpenAiResponsesAdapter::new_managed_with_options(
                "fixture",
                reqwest::Client::new(),
                crate::test_support::api_key("token"),
                base,
                "deepseek-r1",
                OpenAiResponsesAdapterOptions {
                    backend,
                    capability_family: CapabilityFamily::OpenAiCompatible,
                    ..Default::default()
                },
            )
        };
        let compatible = adapter(
            "https://gateway.example.test/v1",
            OpenAiResponsesBackend::Api,
        );
        let (body, _) = compatible
            .prepare_responses_request(&input, true, false)
            .unwrap();
        let items = body["input"].as_array().unwrap();
        assert_eq!(items[0]["role"], "user");
        let sequence: Vec<_> = items[1..]
            .iter()
            .map(|item| item["type"].as_str().unwrap())
            .collect();
        assert_eq!(
            sequence,
            [
                "reasoning",
                "function_call",
                "function_call_output",
                "reasoning",
                "function_call",
                "function_call_output"
            ]
        );
        assert_eq!(items[1], reasoning);
        assert_eq!(items[4], reasoning);
        assert_eq!(items[5]["call_id"], "call_second");

        let opaque =
            json!({"type":"reasoning","encrypted_content":"opaque","content":reasoning["content"]});
        input.turns[1]
            .provider_state
            .openai_reasoning_items
            .push(opaque.clone());
        input.turns[3]
            .provider_state
            .openai_reasoning_items
            .push(opaque);
        for (base, backend) in [
            ("https://api.openai.com/v1", OpenAiResponsesBackend::Api),
            (
                "https://chatgpt.com/backend-api/codex",
                OpenAiResponsesBackend::ChatgptCodex,
            ),
        ] {
            let (body, _) = adapter(base, backend)
                .prepare_responses_request(&input, true, false)
                .unwrap();
            let replayed: Vec<_> = body["input"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|item| item["type"] == "reasoning")
                .cloned()
                .collect();
            assert_eq!(
                replayed,
                [json!({"type":"reasoning","encrypted_content":"opaque"})]
            );
        }
    }

    #[test]
    fn responses_omits_plaintext_reasoning_on_prior_or_text_only_turns() {
        let plaintext = json!({
            "type": "reasoning",
            "summary": [{"type": "summary_text", "text": "thinking"}],
            "content": [{"type": "reasoning_text", "text": "thinking"}]
        });
        let input: CompletionRequest = serde_json::from_value(json!({
            "model": "deepseek/deepseek-v4.1-flash",
            "messages": [
                {"role": "user", "parts": [{"type": "text", "text": "你好"}]},
                {
                    "role": "assistant",
                    "parts": [{"type": "text", "text": "你好！有什么可以帮你的吗？"}],
                    "provider_state": {
                        "assistant_reasoning_field": "reasoning_content",
                        "openai_reasoning_items": [plaintext]
                    }
                },
                {"role": "user", "parts": [{"type": "text", "text": "你是谁？"}]}
            ]
        }))
        .unwrap();
        let compatible = OpenAiResponsesAdapter::new_managed_with_options(
            "fixture",
            reqwest::Client::new(),
            crate::test_support::api_key("token"),
            "https://gateway.example.test/v1",
            "deepseek/deepseek-v4.1-flash",
            OpenAiResponsesAdapterOptions {
                backend: OpenAiResponsesBackend::Api,
                capability_family: CapabilityFamily::OpenAiCompatible,
                ..Default::default()
            },
        );
        let (body, _, has_plaintext_reasoning) = compatible
            .prepare_responses_request_tracked(&input, true, false)
            .unwrap();
        assert!(!has_plaintext_reasoning);
        let items = body["input"].as_array().unwrap();
        assert!(
            items
                .iter()
                .all(|item| item.get("type") != Some(&json!("reasoning"))),
            "prior text-only turns must not replay unencrypted reasoning items: {items:?}"
        );
        assert_eq!(items.len(), 3);
        assert_eq!(items[0]["type"], "message");
        assert_eq!(items[0]["role"], "user");
        assert_eq!(items[1]["type"], "message");
        assert_eq!(items[1]["role"], "assistant");
        assert_eq!(items[1]["content"][0]["type"], "output_text");
        assert_eq!(items[2]["type"], "message");
        assert_eq!(items[2]["role"], "user");
    }

    #[test]
    fn responses_strip_reasoning_content_drops_unencrypted_items_and_keeps_encrypted() {
        let plaintext = json!({"type":"reasoning","summary":[{"type":"summary_text","text":"s"}],"content":[{"type":"reasoning_text","text":"c"}]});
        let encrypted = json!({"type":"reasoning","encrypted_content":"opaque","content":[{"type":"reasoning_text","text":"c"}]});
        let input: CompletionRequest = serde_json::from_value(json!({
            "model": "deepseek-r1",
            "messages": [
                {"role": "user", "parts": [{"type": "text", "text": "Run tool"}]},
                {
                    "role": "assistant",
                    "parts": [{"type": "tool_call", "id": "call_1", "function": "tools_call", "arguments_json": "{}"}],
                    "provider_state": {
                        "assistant_reasoning_field": "reasoning_content",
                        "openai_reasoning_items": [plaintext, encrypted]
                    }
                },
                {"role": "tool", "parts": [{"type": "tool_result", "tool_call_id": "call_1", "function": "tools_call", "output_json": "{}"}]}
            ]
        }))
        .unwrap();
        let compatible = OpenAiResponsesAdapter::new_managed_with_options(
            "fixture",
            reqwest::Client::new(),
            crate::test_support::api_key("token"),
            "https://gateway.example.test/v1",
            "deepseek-r1",
            OpenAiResponsesAdapterOptions {
                backend: OpenAiResponsesBackend::Api,
                capability_family: CapabilityFamily::OpenAiCompatible,
                ..Default::default()
            },
        );
        let (unstripped, _, had_plaintext) = compatible
            .prepare_responses_request_tracked(&input, true, false)
            .unwrap();
        assert!(had_plaintext);
        assert_eq!(
            unstripped["input"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|item| item["type"] == "reasoning")
                .count(),
            2
        );

        let (stripped, _, had_plaintext_after) = compatible
            .prepare_responses_request_tracked(&input, true, true)
            .unwrap();
        assert!(!had_plaintext_after);
        let replayed: Vec<_> = stripped["input"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item["type"] == "reasoning")
            .cloned()
            .collect();
        assert_eq!(
            replayed,
            [json!({"type":"reasoning","encrypted_content":"opaque"})]
        );
    }

    #[test]
    fn responses_builds_cacheable_instructions_and_preserves_codex_streaming() {
        let public = transport(OpenAiResponsesBackend::Api);
        let codex = transport(OpenAiResponsesBackend::ChatgptCodex);
        let mut input = request("gpt-6.2");
        input.thinking = Some(agena_domain::ThinkingRequest::Effort {
            effort: agena_domain::ReasoningEffort::Max,
        });
        input.response_format = Some(agena_provider::ResponseFormat::JsonSchema {
            name: "example".into(),
            schema: json!({"type":"object"}),
            strict: Some(true),
        });
        let (body, _) = public
            .prepare_responses_request(&input, false, false)
            .unwrap();
        assert_eq!(body["stream"], false);
        assert!(body.get("instructions").is_none());
        assert_eq!(body["input"][0]["role"], "developer");
        assert_eq!(
            body["input"][0]["content"][0]["text"],
            "Stable instructions"
        );
        assert_eq!(body["text"]["format"]["strict"], true);
        assert_eq!(body["reasoning"]["effort"], "max");

        input
            .request_override
            .body_patch
            .insert("stream".into(), false.into());
        let (body, _) = codex
            .prepare_responses_request(&input, false, false)
            .unwrap();
        assert_eq!(body["stream"], true);
        assert_eq!(body["instructions"], "Stable instructions");
        assert_eq!(body["input"][0]["role"], "user");
    }

    #[test]
    fn chat_builds_search_options_and_guards_single_choice_and_stop_support() {
        let chat = OpenAiChatCompletionsAdapter::new_managed_with_options(
            "openrouter::openai_chat_completions",
            reqwest::Client::new(),
            crate::test_support::api_key("token"),
            "https://gateway.example.test/v1",
            "gpt-5-search-api",
            OpenAiChatCompletionsAdapterOptions {
                capability_family: CapabilityFamily::OpenAiCompatible,
                ..Default::default()
            },
        );
        let mut input = request("gpt-5-search-api");
        input.provider_native_tools.routes.web_search =
            Some(ProviderNativeToolRoute::ProviderHosted);
        input
            .provider_native_tools
            .hosted
            .web_search
            .user_location
            .city = Some("Paris".into());
        input.response_format = Some(agena_provider::ResponseFormat::JsonSchema {
            name: "example".into(),
            schema: json!({"type":"object"}),
            strict: Some(false),
        });
        let (body, _, _) = chat.prepare_chat_request(&input, true).unwrap();
        assert_eq!(body["response_format"]["json_schema"]["strict"], false);
        assert_eq!(body["cache_control"]["type"], "ephemeral");
        assert_eq!(
            body["web_search_options"]["user_location"],
            json!({
                "type":"approximate", "approximate":{"city":"Paris"},
            })
        );

        input.provider_native_tools.routes.web_search = None;
        input.model = ModelId::new("openai/o4-mini-2025-04-16");
        input.stop_sequences = vec!["END".into()];
        assert!(matches!(
            chat.prepare_chat_request(&input, false),
            Err(ProviderError::Config(_))
        ));
        assert!(matches!(
            transport(OpenAiResponsesBackend::Api).prepare_responses_request(&input, false, false),
            Err(ProviderError::Config(_))
        ));

        input.stop_sequences.clear();
        input
            .request_override
            .body_patch
            .insert("n".into(), json!(2));
        assert!(matches!(
            chat.prepare_chat_request(&input, true),
            Err(ProviderError::Config(_))
        ));
    }

    #[test]
    fn compaction_usage_is_retained_and_only_provider_items_replay() {
        let checkpoint = json!({ "type": "compaction", "encrypted_content": "opaque", "extra": {"future": true} });
        let raw = serde_json::from_value::<super::super::OpenAiResponsesCompactResponse>(json!({
            "output": [checkpoint],
            "usage": {"input_tokens": 30, "output_tokens": 5, "total_tokens": 35},
        }))
        .unwrap();
        let agena_provider::ProviderCompactionOutput::OpenAiResponses { items } =
            raw.into_compaction_output("fixture").unwrap();
        assert_eq!(items[0], checkpoint);
        assert_eq!(items[1]["usage"]["total_tokens"], 35);
        let mut input = request("gpt-5");
        input.provider_compaction =
            Some(agena_provider::ProviderCompactionContext::OpenAiResponses { items });
        let (body, _) = transport(OpenAiResponsesBackend::Api)
            .prepare_responses_request(&input, false, false)
            .unwrap();
        assert_eq!(body["input"].as_array().unwrap().len(), 2);
        assert_eq!(body["input"][0], checkpoint);
        assert_eq!(body["input"][1]["role"], "user");
    }

    #[test]
    fn responses_validates_explicit_hosted_routes_and_defaults_code_container() {
        let public = transport(OpenAiResponsesBackend::Api);
        let codex = transport(OpenAiResponsesBackend::ChatgptCodex);
        let mut input = request("gpt-5");
        input.provider_native_tools.routes.file_search =
            Some(ProviderNativeToolRoute::ProviderHosted);
        assert!(matches!(
            public.validate_responses_native_tools(&input),
            Err(ProviderError::Config(_))
        ));
        input
            .provider_native_tools
            .hosted
            .file_search
            .vector_store_ids = vec!["vs_fixture".into()];
        assert!(matches!(
            codex.validate_responses_native_tools(&input),
            Err(ProviderError::Config(_))
        ));
        input.provider_native_tools.routes.code_execution =
            Some(ProviderNativeToolRoute::ProviderHosted);
        input.provider_native_tools.routes.file_search = None;
        assert!(matches!(
            codex.validate_responses_native_tools(&input),
            Err(ProviderError::Config(_))
        ));
        let (body, _) = public
            .prepare_responses_request(&input, false, false)
            .unwrap();
        assert_eq!(
            body["tools"][0],
            json!({"type":"code_interpreter","container":{"type":"auto"}})
        );
    }
}
