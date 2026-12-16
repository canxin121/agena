use std::{
    collections::{BTreeMap, HashMap, HashSet},
    sync::{Arc, RwLock},
};

use agena_domain::*;
use agena_provider::{
    CapabilityFamily, CapabilityResolver, CompletionFinishReason, CompletionRequest,
    CompletionStreamEvent, CompletionToolCall, CompletionUsage, OllamaFunctionDefinition,
    OllamaModelDetails, OllamaOptions, OllamaRequestFunctionCall, OllamaThinking,
    OllamaToolDefinition, ProviderErrorKind, ResponseFormat, StreamResumePolicy,
};
use async_trait::async_trait;
use futures_core::Stream;
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize, de::IgnoredAny};
use serde_json::{Value, value::RawValue};
use tokio::sync::OnceCell;

use crate::{
    ProviderError,
    provider::{
        CompletionResponse, ManagedCredential, ModelRuntime, authenticated, sse, utils,
        wire_message,
    },
};

const ADAPTER_KIND: &str = "ollama";
const SHOW_CONCURRENCY: usize = 4;

#[derive(Clone)]
/// Adapter for Ollama.
pub struct OllamaAdapter {
    id: String,
    client: reqwest::Client,
    credential: ManagedCredential,
    extra_headers: BTreeMap<String, String>,
    capability_family: CapabilityFamily,
    models_url: Option<String>,
    base_url: String,
    default_model: ModelId,
    model_info: Arc<RwLock<HashMap<String, CachedModelInfo>>>,
    show_permits: Arc<tokio::sync::Semaphore>,
}

impl OllamaAdapter {
    pub fn new_managed_with_options(
        id: impl Into<String>,
        client: reqwest::Client,
        credential: ManagedCredential,
        base_url: impl Into<String>,
        default_model: impl Into<String>,
        dialect: &agena_provider::AdapterDialectPatch,
    ) -> Self {
        let mut extra_headers =
            BTreeMap::from([("user-agent".to_owned(), AGENA_USER_AGENT.to_owned())]);
        for (name, value) in &dialect.request_rules.static_headers {
            extra_headers.insert(name.to_ascii_lowercase(), value.clone());
        }
        Self {
            id: id.into(),
            client,
            credential,
            base_url: utils::normalize_base_url(base_url.into().as_str()),
            capability_family: dialect
                .capability_family
                .map_or(CapabilityFamily::OpenAiCompatible, Into::into),
            models_url: dialect.default_models_url.clone(),
            extra_headers,
            default_model: ModelId::new(default_model),
            model_info: Arc::default(),
            show_permits: Arc::new(tokio::sync::Semaphore::new(SHOW_CONCURRENCY)),
        }
    }

    async fn send(
        &self,
        operation: &str,
        path: &str,
        body: Option<&utils::PreparedJsonBody>,
        request_headers: &BTreeMap<String, String>,
    ) -> Result<reqwest::Response, ProviderError> {
        authenticated::send(
            &self.id,
            &self.credential,
            authenticated::KeyPlacement::Header("authorization", Some("Bearer")),
            &[],
            |endpoint_override| {
                let base = endpoint_override.unwrap_or(&self.base_url);
                let endpoint = match self
                    .models_url
                    .as_ref()
                    .filter(|_| endpoint_override.is_none() && path == "api/tags")
                {
                    Some(endpoint) => endpoint.clone(),
                    None => utils::append_provider_url_path(base, path)?,
                };
                let mut headers = self.extra_headers.clone();
                for (key, value) in request_headers {
                    headers.retain(|existing, _| !existing.eq_ignore_ascii_case(key));
                    headers.insert(key.clone(), value.clone());
                }
                let (method, request) = if let Some(body) = body {
                    headers.insert("content-type".into(), "application/json".into());
                    ("POST", self.client.post(&endpoint).body(body.bytes()))
                } else {
                    ("GET", self.client.get(&endpoint))
                };
                utils::adapter_log_http_request_prepared(
                    &self.id,
                    ADAPTER_KIND,
                    operation,
                    method,
                    &endpoint,
                    &headers,
                    body,
                );
                Ok(utils::apply_resolved_request_headers(request, &headers))
            },
        )
        .await
    }

    fn to_chat_request<'a>(
        &self,
        request: &'a CompletionRequest,
        stream: bool,
    ) -> Result<OllamaChatRequest<'a>, ProviderError> {
        let num_ctx = request
            .request_override
            .body_patch
            .get("options")
            .and_then(|options| options.get("num_ctx"))
            .map(|value| {
                positive_token_count(value).ok_or_else(|| {
                    ProviderError::Config("Ollama options.num_ctx must be a positive u32".into())
                })
            })
            .transpose()?;
        Ok(OllamaChatRequest {
            model: &request.model,
            messages: to_ollama_messages(request)?,
            tools: (!request.disable_tools && !request.tool_api_functions.is_empty()).then(|| {
                request
                    .tool_api_functions
                    .iter()
                    .map(|tool| OllamaToolDefinition {
                        kind: "function",
                        function: OllamaFunctionDefinition {
                            name: tool.name.clone(),
                            description: tool.description.clone(),
                            parameters: tool.input_schema.clone(),
                        },
                    })
                    .collect()
            }),
            stream,
            options: ChatOptions {
                sampling: OllamaOptions {
                    temperature: request.temperature,
                    num_predict: request.max_output_tokens,
                    stop: request.stop_sequences.clone(),
                    top_p: request.top_p,
                    top_k: request.top_k,
                    seed: request.seed,
                },
                num_ctx,
            },
            think: request.thinking.as_ref().map(|thinking| {
                let info = self.cached_model_info(&request.model);
                ollama_thinking(&request.model, thinking, info.as_deref())
            }),
            format: match request.response_format.as_ref() {
                Some(ResponseFormat::JsonObject) => Some(Value::String("json".to_owned())),
                Some(ResponseFormat::JsonSchema { schema, .. }) => Some(schema.clone()),
                Some(ResponseFormat::Text) | None => None,
            },
        })
    }

    async fn send_chat_request(
        &self,
        request: CompletionRequest,
        stream: bool,
        operation: &str,
    ) -> Result<(ModelId, reqwest::Response), ProviderError> {
        let adapter = self.clone();
        let body_patch = request.request_override.body_patch.clone();
        let request_headers = request.request_override.headers.clone();
        let (model, body) = utils::prepare_request_with(move || {
            let body = adapter.to_chat_request(&request, stream)?;
            let body = utils::prepare_request_body_sync(&body, &body_patch)?;
            Ok((request.model, body))
        })
        .await?;
        let response = self
            .send(operation, "api/chat", Some(&body), &request_headers)
            .await?;
        Ok((model, response))
    }

    async fn fetch_show(&self, model: &ModelId) -> Result<Arc<OllamaModelInfo>, ProviderError> {
        const OPERATION: &str = "list_models.show";

        let _permit = self
            .show_permits
            .acquire()
            .await
            .map_err(|error| ProviderError::Internal(error.to_string()))?;
        let body =
            utils::prepare_request_body(serde_json::json!({ "model": model }), BTreeMap::new())
                .await?;
        let response = self
            .send(OPERATION, "api/show", Some(&body), &BTreeMap::new())
            .await?;
        let show: ShowResponse =
            utils::parse_json_response_logged(&self.id, ADAPTER_KIND, OPERATION, response).await?;
        Ok(Arc::new(show.into_model_info()))
    }

    fn cached_model_info(&self, model: &ModelId) -> Option<Arc<OllamaModelInfo>> {
        self.model_info
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(model_cache_key(model).as_ref())?
            .info
            .get()
            .cloned()
    }

    fn show_cache_entries(
        &self,
        tags: Vec<TagModel>,
    ) -> Vec<(ModelId, Option<String>, ModelInfoCell)> {
        let mut cache = self
            .model_info
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut entries = HashMap::new();
        let mut models = Vec::new();
        for tag in tags {
            let Some(id) = [tag.model, tag.name]
                .into_iter()
                .flatten()
                .find_map(|id| ModelId::try_new(id).ok())
            else {
                continue;
            };
            let key = model_cache_key(&id).into_owned();
            if entries.contains_key(&key) {
                continue;
            }
            let digest = tag
                .digest
                .and_then(|digest| utils::normalize_optional_text(Some(digest)));
            // Without a digest the tag can move without a change we can observe.
            let info = cache
                .remove(&key)
                .filter(|previous| digest.is_some() && previous.digest == digest)
                .map_or_else(Arc::default, |previous| previous.info);
            entries.insert(
                key,
                CachedModelInfo {
                    digest,
                    info: info.clone(),
                },
            );
            let display_name = tag
                .details
                .and_then(|details| utils::normalize_optional_text(details.family));
            models.push((id, display_name, info));
        }
        *cache = entries;
        models
    }

    fn model_with_info(
        &self,
        id: ModelId,
        display_name: Option<String>,
        info: Option<&OllamaModelInfo>,
    ) -> Model {
        Model {
            provider_id: ProviderId::new(self.id.clone()),
            adapter_id: None,
            capabilities: model_capabilities(&id, info),
            metadata: model_metadata(&id, info),
            id,
            catalog_model_id: None,
            display_name,
            native_compaction: true,
            thinking_modes: Vec::new(),
            speed_modes: BTreeMap::new(),
        }
    }

    fn completion_from_response(
        &self,
        fallback_model: ModelId,
        response: OllamaChatResponse,
    ) -> Result<CompletionResponse, ProviderError> {
        if !response.done {
            return Err(ProviderError::classified(
                &self.id,
                ProviderErrorKind::MalformedResponse,
                "Ollama chat response is missing done=true",
                true,
            ));
        }
        let mut usage = TokenCounts::default();
        usage.update(&response);
        let message = response.message.unwrap_or_default();
        let tool_calls = parse_tool_calls(&self.id, message.tool_calls, &mut 0)?
            .into_iter()
            .map(|tool| CompletionToolCall::Function {
                id: tool.id,
                name: tool.name,
                arguments_json: tool.arguments_json,
            })
            .collect::<Vec<_>>();
        Ok(CompletionResponse {
            provider_id: ProviderId::new(self.id.clone()),
            model: response.model.unwrap_or(fallback_model),
            text: message.content.unwrap_or_default(),
            reasoning_text: message.thinking.filter(|value| !value.is_empty()),
            finish_reason: CompletionFinishReason::normalize_with_tool_calls(
                CompletionFinishReason::from_provider(response.done_reason.as_deref()),
                !tool_calls.is_empty(),
            ),
            tool_calls,
            usage: usage.into_completion(),
            provider_metadata: None,
        })
    }
}

#[async_trait]
impl ModelRuntime for OllamaAdapter {
    fn id(&self) -> &str {
        &self.id
    }

    fn default_model(&self) -> &ModelId {
        &self.default_model
    }

    fn capability_family(&self) -> Option<CapabilityFamily> {
        Some(self.capability_family)
    }

    fn model_capabilities(&self, model: &ModelId) -> ModelCapabilities {
        model_capabilities(model, self.cached_model_info(model).as_deref())
    }

    fn model_metadata(&self, model: &ModelId) -> ModelMetadata {
        model_metadata(model, self.cached_model_info(model).as_deref())
    }

    fn validate_media_inputs_for_adapter(
        &self,
        _: Option<&AdapterId>,
        _: &ModelId,
        attachments: &[AttachmentItem],
    ) -> Result<(), ProviderError> {
        // The registry checks the selected route's vision capability, including
        // user-declared capabilities. Validate the wire format here.
        for item in attachments
            .iter()
            .filter(|item| !is_textual_reference(item))
        {
            image_data(item)?;
        }
        Ok(())
    }

    fn stream_resume_policy(&self) -> StreamResumePolicy {
        StreamResumePolicy::ReplaySafePrefix
    }

    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        if let Some(models) = crate::provider::authenticated::plugin_models(
            &self.credential,
            ADAPTER_KIND,
            &self.base_url,
            "",
        )
        .await?
        {
            return Ok(models);
        }
        let response = self
            .send("list_models", "api/tags", None, &BTreeMap::new())
            .await?;
        let payload: TagsResponse =
            utils::parse_json_response_logged(&self.id, ADAPTER_KIND, "list_models", response)
                .await?;
        Ok(stream::iter(self.show_cache_entries(payload.models))
            .map(|(id, display_name, info)| async move {
                let info = match info.get_or_try_init(|| self.fetch_show(&id)).await {
                    Ok(info) => Some(info.as_ref()),
                    Err(error) => {
                        tracing::debug!(
                            provider = %self.id,
                            model = %id,
                            kind = ?error.provider_error_kind(),
                            "Ollama model metadata is unavailable"
                        );
                        None
                    }
                };
                self.model_with_info(id, display_name, info)
            })
            .buffered(SHOW_CONCURRENCY)
            .collect()
            .await)
    }

    async fn complete(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        const OPERATION: &str = "complete.chat";

        let (model, response) = self.send_chat_request(request, false, OPERATION).await?;
        let envelope: ChatEnvelope =
            utils::parse_json_response_logged(&self.id, ADAPTER_KIND, OPERATION, response).await?;
        self.completion_from_response(model, envelope.into_chat(&self.id)?)
    }

    async fn complete_stream(
        &self,
        request: CompletionRequest,
    ) -> Result<
        std::pin::Pin<Box<dyn Stream<Item = Result<CompletionStreamEvent, ProviderError>> + Send>>,
        ProviderError,
    > {
        const OPERATION: &str = "complete_stream.chat";

        let (model, response) = self.send_chat_request(request, true, OPERATION).await?;
        if !response.status().is_success() {
            return Err(utils::http_status_error_from_response_logged(
                &self.id,
                ADAPTER_KIND,
                OPERATION,
                response,
            )
            .await);
        }
        utils::adapter_log_http_response_open(
            &self.id,
            ADAPTER_KIND,
            OPERATION,
            response.status(),
            response.headers(),
        );
        let mut events = sse::typed_json_lines::<ChatEnvelope>(
            response,
            sse::NdjsonUtf8::Strict,
            Some(sse::StreamTrace {
                provider_id: self.id.clone(),
                adapter_kind: ADAPTER_KIND.to_owned(),
                operation: OPERATION.to_owned(),
            }),
        );
        let provider_id = ProviderId::new(self.id.clone());

        let stream = async_stream::try_stream! {
            let mut usage = TokenCounts::default();
            let mut finish_reason = None;
            let mut tool_snapshots = ToolSnapshots::default();
            let mut budget = sse::StreamAccumulatorBudget::new(64 * 1024 * 1024, 1_048_576);

            while let Some(envelope) = events.next().await {
                let chunk = envelope
                    .map_err(|error| utils::json_stream_error(provider_id.as_ref(), error))?
                    .into_chat(provider_id.as_ref())?;
                usage.update(&chunk);
                finish_reason = utils::normalize_optional_text(chunk.done_reason).or(finish_reason);

                if let Some(message) = chunk.message {
                    if let Some(delta) = message.thinking.filter(|value| !value.is_empty()) {
                        yield CompletionStreamEvent::ThinkingDelta {
                            provider_id: provider_id.clone(),
                            model: model.clone(),
                            delta,
                        };
                    }
                    if let Some(delta) = message.content.filter(|value| !value.is_empty()) {
                        yield CompletionStreamEvent::TextDelta {
                            provider_id: provider_id.clone(),
                            model: model.clone(),
                            delta,
                        };
                    }
                    for call in tool_snapshots.update(provider_id.as_ref(), message.tool_calls, &mut budget)? {
                        yield CompletionStreamEvent::ToolCallSnapshot {
                            provider_id: provider_id.clone(),
                            model: model.clone(),
                            stream_key: call.key,
                            id: Some(call.id),
                            name: Some(call.name),
                            arguments_json: call.arguments_json,
                            authoritative: true,
                        };
                    }
                }
                if chunk.done {
                    yield CompletionStreamEvent::Completed {
                        provider_id: provider_id.clone(),
                        model: chunk.model.unwrap_or(model),
                        finish_reason: CompletionFinishReason::normalize_with_tool_calls(
                            CompletionFinishReason::from_provider(finish_reason.as_deref()),
                            tool_snapshots.saw_call(),
                        ),
                        usage: usage.into_completion(),
                        provider_metadata: None,
                        end_turn: None,
                    };
                    return;
                }
            }

            utils::require_terminal_stream_event(provider_id.as_ref(), "Ollama (done=true)", false)?;
        };
        Ok(Box::pin(stream))
    }
}

#[derive(Serialize)]
struct OllamaChatRequest<'a> {
    model: &'a ModelId,
    messages: Vec<ChatMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tools: Option<Vec<OllamaToolDefinition>>,
    stream: bool,
    #[serde(skip_serializing_if = "ChatOptions::is_empty")]
    options: ChatOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    think: Option<OllamaThinking>,
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<Value>,
}

#[derive(Serialize)]
struct ChatOptions {
    #[serde(flatten)]
    sampling: OllamaOptions,
    #[serde(skip_serializing_if = "Option::is_none")]
    num_ctx: Option<u32>,
}

impl ChatOptions {
    fn is_empty(&self) -> bool {
        self.sampling.is_empty() && self.num_ctx.is_none()
    }
}

#[derive(Default, Serialize)]
struct ChatMessage {
    role: &'static str,
    content: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    thinking: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    images: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    tool_calls: Vec<ReplayToolCall>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_id: Option<String>,
}

impl ChatMessage {
    fn with_role(role: &'static str) -> Self {
        Self {
            role,
            ..Self::default()
        }
    }

    fn flush(&mut self, messages: &mut Vec<Self>) {
        if !self.content.trim().is_empty()
            || self.thinking.is_some()
            || !self.images.is_empty()
            || !self.tool_calls.is_empty()
        {
            let role = self.role;
            messages.push(std::mem::replace(self, Self::with_role(role)));
        }
    }
}

#[derive(Serialize)]
struct ReplayToolCall {
    id: String,
    function: OllamaRequestFunctionCall,
}

fn to_ollama_messages(request: &CompletionRequest) -> Result<Vec<ChatMessage>, ProviderError> {
    use wire_message::WirePart;

    let mut messages = Vec::new();
    if let Some(system) = request
        .system
        .as_ref()
        .filter(|value| !value.trim().is_empty())
    {
        messages.push(ChatMessage {
            role: "system",
            content: system.clone(),
            ..ChatMessage::default()
        });
    }
    for run in &request.turns {
        let role = match run.role {
            Role::User => "user",
            Role::Assistant => "assistant",
            Role::System => "system",
            Role::Tool => "tool",
        };
        let mut message = ChatMessage::with_role(role);
        // Session history stores each call beside its result within a round.
        // Ollama expects the assistant's full call batch before any results.
        let mut tool_results = Vec::new();
        for part in wire_message::project(run) {
            match part {
                WirePart::Text { text } => message.content.push_str(&text),
                WirePart::Reasoning { text } if !text.is_empty() => {
                    message
                        .thinking
                        .get_or_insert_with(String::new)
                        .push_str(&text);
                }
                WirePart::Reasoning { .. } => {}
                WirePart::SystemMessage { text } => {
                    message.flush(&mut messages);
                    messages.append(&mut tool_results);
                    messages.push(ChatMessage {
                        role: "system",
                        content: text,
                        ..ChatMessage::default()
                    });
                }
                WirePart::Attachment { item } if is_textual_reference(&item) => {
                    message.content.push_str(&wire_message::hint_text(&item));
                }
                WirePart::Attachment { item } => message.images.push(image_data(&item)?.to_owned()),
                WirePart::ToolCall {
                    id,
                    function,
                    arguments_json,
                } => {
                    if message.role != "assistant" {
                        message.flush(&mut messages);
                        message.role = "assistant";
                    }
                    let arguments = parse_arguments_json(&arguments_json)
                        .and_then(tool_arguments)
                        .map_err(|message| {
                            ProviderError::Config(format!(
                                "cannot replay Ollama tool call: {message}"
                            ))
                        })?;
                    message.tool_calls.push(ReplayToolCall {
                        id,
                        function: OllamaRequestFunctionCall {
                            name: function.function_name().to_owned(),
                            arguments,
                        },
                    });
                }
                WirePart::ToolResult {
                    tool_call_id,
                    function,
                    output_json,
                    attachments,
                    ..
                } => {
                    tool_results.push(ChatMessage {
                        role: "tool",
                        content: output_json,
                        tool_name: Some(function.function_name().to_owned()),
                        tool_call_id: Some(tool_call_id),
                        images: attachments
                            .iter()
                            .map(|item| image_data(item).map(str::to_owned))
                            .collect::<Result<_, _>>()?,
                        ..ChatMessage::default()
                    });
                }
            }
        }
        message.flush(&mut messages);
        messages.extend(tool_results);
    }
    Ok(messages)
}

fn is_textual_reference(item: &AttachmentItem) -> bool {
    matches!(
        item.source,
        AttachmentSource::LocalPath { .. } | AttachmentSource::Unavailable { .. }
    )
}

fn image_data(item: &AttachmentItem) -> Result<&str, ProviderError> {
    let mime = wire_message::normalized_mime(&item.mime);
    if item.kind == AttachmentKind::Image
        && matches!(
            mime.as_ref(),
            "image/png" | "image/jpeg" | "image/webp" | "image/gif"
        )
        && let Some((embedded_mime, data)) = wire_message::base64_with_mime_ref(item)
        && embedded_mime == mime
    {
        return Ok(data);
    }
    Err(ProviderError::Config(format!(
        "Ollama requires inline image bytes with a matching image MIME type for {}",
        item.summary_label()
    )))
}

fn ollama_thinking(
    model: &ModelId,
    request: &ThinkingRequest,
    info: Option<&OllamaModelInfo>,
) -> OllamaThinking {
    let level = match request {
        ThinkingRequest::Disabled | ThinkingRequest::Budget { budget_tokens: 0 } => {
            return OllamaThinking::Enabled(false);
        }
        ThinkingRequest::Effort { effort }
        | ThinkingRequest::Adaptive {
            effort: Some(effort),
            ..
        } => Some(*effort),
        ThinkingRequest::Budget { .. } | ThinkingRequest::Adaptive { .. } => None,
    };
    let legacy_gpt_oss = model
        .as_ref()
        .rsplit('/')
        .next()
        .is_some_and(|name| name == "gpt-oss" || name.starts_with("gpt-oss:"));
    if let Some(effort) = level {
        let common_level = match effort {
            ReasoningEffort::Minimal | ReasoningEffort::Low => "low",
            ReasoningEffort::Medium => "medium",
            ReasoningEffort::High | ReasoningEffort::Xhigh | ReasoningEffort::Max => "high",
        };
        if let Some(controls) = info.and_then(|info| info.thinking.as_ref()) {
            for level in [effort.as_ref(), common_level] {
                let level = OllamaThinking::Level(level.to_owned());
                if controls.values.contains(&level) {
                    return level;
                }
            }
        } else if legacy_gpt_oss {
            return OllamaThinking::Level(common_level.to_owned());
        }
    }
    OllamaThinking::Enabled(true)
}

enum ChatEnvelope {
    Error(Value),
    Chat(OllamaChatResponse),
}

impl<'de> Deserialize<'de> for ChatEnvelope {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct ErrorProbe {
            error: Option<IgnoredAny>,
        }

        // Inspect the envelope before decoding any chat fields. The raw
        // borrow skips allocations for frames that contain ordinary deltas.
        let raw = <&RawValue>::deserialize(deserializer)?.get();
        let probe: ErrorProbe = serde_json::from_str(raw).map_err(serde::de::Error::custom)?;
        if probe.error.is_some() {
            serde_json::from_str(raw)
                .map(Self::Error)
                .map_err(serde::de::Error::custom)
        } else {
            serde_json::from_str(raw)
                .map(Self::Chat)
                .map_err(serde::de::Error::custom)
        }
    }
}

impl ChatEnvelope {
    fn into_chat(self, provider: &str) -> Result<OllamaChatResponse, ProviderError> {
        match self {
            Self::Chat(chat) => Ok(chat),
            Self::Error(error) => Err(utils::chat_stream_error(provider, &error).unwrap_or_else(
                || {
                    ProviderError::classified(
                        provider,
                        ProviderErrorKind::MalformedResponse,
                        "invalid Ollama error envelope",
                        true,
                    )
                },
            )),
        }
    }
}

#[derive(Deserialize)]
struct OllamaChatResponse {
    model: Option<ModelId>,
    message: Option<ChatMessageResponse>,
    #[serde(default)]
    done: bool,
    done_reason: Option<String>,
    prompt_eval_count: Option<u64>,
    prompt_eval_cached_count: Option<u64>,
    eval_count: Option<u64>,
}

#[derive(Default, Deserialize)]
struct ChatMessageResponse {
    content: Option<String>,
    thinking: Option<String>,
    #[serde(default)]
    tool_calls: Vec<WireToolCall>,
}

#[derive(Deserialize)]
struct WireToolCall {
    id: Option<String>,
    function: WireFunctionCall,
}

#[derive(Deserialize)]
struct WireFunctionCall {
    index: Option<usize>,
    name: String,
    #[serde(default = "empty_tool_arguments")]
    arguments: Value,
}

fn empty_tool_arguments() -> Value {
    Value::Object(Default::default())
}

struct ParsedToolCall {
    key: String,
    id: String,
    name: String,
    arguments_json: String,
    stable: bool,
}

#[derive(Default)]
struct ToolSnapshots {
    next_fallback: usize,
    stable: HashMap<String, (String, String)>,
}

impl ToolSnapshots {
    fn saw_call(&self) -> bool {
        self.next_fallback != 0 || !self.stable.is_empty()
    }

    fn update(
        &mut self,
        provider: &str,
        calls: Vec<WireToolCall>,
        budget: &mut sse::StreamAccumulatorBudget,
    ) -> Result<Vec<ParsedToolCall>, ProviderError> {
        let mut snapshots = Vec::new();
        for call in parse_tool_calls(provider, calls, &mut self.next_fallback)? {
            if call.stable
                && let Some((name, arguments)) = self.stable.get(&call.key)
            {
                if name != &call.name {
                    return Err(tool_protocol_error(
                        provider,
                        "Ollama changed the function name for a tool call",
                    ));
                }
                if arguments == &call.arguments_json {
                    continue;
                }
            }
            budget
                .charge(
                    call.key.len() + call.name.len() + call.arguments_json.len(),
                    1,
                )
                .map_err(|error| utils::json_stream_error(provider, error))?;
            if call.stable {
                self.stable.insert(
                    call.key.clone(),
                    (call.name.clone(), call.arguments_json.clone()),
                );
            }
            snapshots.push(call);
        }
        Ok(snapshots)
    }
}

fn parse_tool_calls(
    provider: &str,
    calls: Vec<WireToolCall>,
    next_fallback: &mut usize,
) -> Result<Vec<ParsedToolCall>, ProviderError> {
    // Repeated indices in one message do not identify individual calls.
    let mut indices = HashSet::new();
    let repeated_indices: HashSet<_> = calls
        .iter()
        .filter_map(|call| call.function.index)
        .filter(|&index| !indices.insert(index))
        .collect();
    calls
        .into_iter()
        .map(|call| {
            let name =
                utils::normalize_optional_text(Some(call.function.name)).ok_or_else(|| {
                    tool_protocol_error(provider, "Ollama returned a call without function.name")
                })?;
            let arguments = tool_arguments(call.function.arguments)
                .map_err(|message| tool_protocol_error(provider, message))?;
            let (key, id, stable) = if let Some(id) = utils::normalize_optional_text(call.id) {
                (format!("id:{id}"), id, true)
            } else if let Some(index) = call
                .function
                .index
                .filter(|index| !repeated_indices.contains(index))
            {
                (format!("idx:{index}"), format!("ollama-call-{index}"), true)
            } else {
                let index = *next_fallback;
                *next_fallback += 1;
                (
                    format!("fallback:{index}"),
                    format!("ollama-call-fallback-{index}"),
                    false,
                )
            };
            Ok(ParsedToolCall {
                key,
                id,
                name,
                arguments_json: arguments.to_string(),
                stable,
            })
        })
        .collect()
}

fn tool_arguments(arguments: Value) -> Result<Value, &'static str> {
    let arguments = match arguments {
        Value::String(json) => parse_arguments_json(&json)?,
        value => value,
    };
    if !arguments.is_object() {
        return Err("Ollama tool arguments must be a JSON object");
    }
    Ok(arguments)
}

fn parse_arguments_json(json: &str) -> Result<Value, &'static str> {
    serde_json::from_str(json).map_err(|_| "Ollama tool arguments contain invalid JSON")
}

fn tool_protocol_error(provider: &str, message: &str) -> ProviderError {
    ProviderError::classified(
        provider,
        ProviderErrorKind::ToolProtocolViolation,
        message,
        false,
    )
}

#[derive(Default)]
struct TokenCounts {
    prompt: Option<u64>,
    cached: Option<u64>,
    output: Option<u64>,
}

impl TokenCounts {
    fn update(&mut self, response: &OllamaChatResponse) {
        self.prompt = response.prompt_eval_count.or(self.prompt);
        self.cached = response.prompt_eval_cached_count.or(self.cached);
        self.output = response.eval_count.or(self.output);
    }

    fn into_completion(self) -> Option<CompletionUsage> {
        let cached = self.cached.unwrap_or_default();
        let prompt = self.prompt.unwrap_or(cached);
        let cache_read_tokens = cached.min(prompt);
        (self.prompt.is_some() || self.cached.is_some() || self.output.is_some()).then_some(
            CompletionUsage {
                requests: 1,
                input_tokens: prompt - cache_read_tokens,
                output_tokens: self.output.unwrap_or_default(),
                cache_read_tokens,
                ..CompletionUsage::default()
            },
        )
    }
}

#[derive(Deserialize)]
struct TagsResponse {
    #[serde(default)]
    models: Vec<TagModel>,
}

#[derive(Deserialize)]
struct TagModel {
    model: Option<String>,
    name: Option<String>,
    digest: Option<String>,
    details: Option<OllamaModelDetails>,
}

#[derive(Deserialize)]
struct ShowResponse {
    capabilities: Option<Vec<String>>,
    thinking: Option<ThinkingControls>,
    #[serde(default)]
    model_info: HashMap<String, Value>,
}

#[derive(Deserialize)]
struct ThinkingControls {
    values: Vec<OllamaThinking>,
}

struct OllamaModelInfo {
    capabilities: Option<Vec<String>>,
    thinking: Option<ThinkingControls>,
    context_window_tokens: Option<u32>,
}

impl ShowResponse {
    fn into_model_info(self) -> OllamaModelInfo {
        let context_window_tokens = self
            .model_info
            .get("general.architecture")
            .and_then(Value::as_str)
            .and_then(|architecture| {
                self.model_info
                    .get(&format!("{architecture}.context_length"))
            })
            .and_then(positive_token_count)
            .or_else(|| {
                self.model_info
                    .iter()
                    .filter(|(name, _)| {
                        name.ends_with(".context_length") || *name == "context_length"
                    })
                    .filter_map(|(_, value)| positive_token_count(value))
                    .max()
            });
        OllamaModelInfo {
            capabilities: self.capabilities,
            thinking: self.thinking,
            context_window_tokens,
        }
    }
}

type ModelInfoCell = Arc<OnceCell<Arc<OllamaModelInfo>>>;

struct CachedModelInfo {
    digest: Option<String>,
    info: ModelInfoCell,
}

fn model_cache_key(model: &ModelId) -> std::borrow::Cow<'_, str> {
    let name = model.as_ref();
    if name
        .rsplit('/')
        .next()
        .is_some_and(|last| !last.contains(':'))
    {
        return format!("{name}:latest").into();
    }
    name.into()
}

fn positive_token_count(value: &Value) -> Option<u32> {
    value
        .as_u64()
        .and_then(|value| u32::try_from(value).ok())
        .filter(|value| *value > 0)
}

fn model_capabilities(model: &ModelId, info: Option<&OllamaModelInfo>) -> ModelCapabilities {
    let mut capabilities = CapabilityResolver::capabilities_for_family(
        agena_provider::default_capability_registry(),
        CapabilityFamily::OpenAiCompatible,
        model.as_ref(),
    );
    if let Some(advertised) = info.and_then(|info| info.capabilities.as_ref()) {
        let support = |name| {
            if advertised.iter().any(|capability| capability == name) {
                CapabilitySupport::Supported
            } else {
                CapabilitySupport::Unsupported
            }
        };
        capabilities.tool_calling = support("tools");
        capabilities.image_input = support("vision");
        capabilities.reasoning = support("thinking");
    }
    if let Some(controls) = info.and_then(|info| info.thinking.as_ref()) {
        capabilities.reasoning = if controls
            .values
            .iter()
            .any(|value| *value != OllamaThinking::Enabled(false))
        {
            CapabilitySupport::Supported
        } else {
            CapabilitySupport::Unsupported
        };
    }
    capabilities
}

fn model_metadata(model: &ModelId, info: Option<&OllamaModelInfo>) -> ModelMetadata {
    let mut metadata = agena_provider::default_model_metadata_registry()
        .metadata_for_family(CapabilityFamily::OpenAiCompatible, model.as_ref());
    if let Some(context) = info.and_then(|info| info.context_window_tokens) {
        metadata.limits.context_window_tokens = Some(context);
    }
    metadata
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn adapter() -> OllamaAdapter {
        OllamaAdapter::new_managed_with_options(
            "ollama-test",
            reqwest::Client::new(),
            crate::test_support::no_auth(),
            "http://localhost:11434",
            "example",
            &Default::default(),
        )
    }

    #[test]
    fn ollama_classifies_in_band_errors_before_decoding_chat_fields() {
        let envelope: ChatEnvelope =
            serde_json::from_str(r#"{"message":27,"done":"invalid","error":"the server is busy"}"#)
                .unwrap();
        let error = envelope.into_chat("ollama-test").err().unwrap();
        assert!(matches!(
            error,
            ProviderError::ProviderClassified {
                provider,
                kind: ProviderErrorKind::Unavailable,
                retryable: true,
                ..
            } if provider == "ollama-test"
        ));
    }

    #[test]
    fn ollama_unary_requires_done_and_preserves_reasoning_and_usage() {
        let adapter = adapter();
        let decode = |value| -> OllamaChatResponse {
            serde_json::from_str::<ChatEnvelope>(value)
                .unwrap()
                .into_chat(adapter.id())
                .ok()
                .unwrap()
        };
        let error = adapter
            .completion_from_response(
                ModelId::new("example"),
                decode(r#"{"done":false,"message":{"content":"unfinished"}}"#),
            )
            .unwrap_err();
        assert_eq!(
            error.provider_error_kind(),
            Some(ProviderErrorKind::MalformedResponse)
        );
        assert!(error.retryable());

        let response = adapter
            .completion_from_response(
                ModelId::new("example"),
                decode(
                    r#"{
                    "done":true,
                    "message":{"content":"answer","thinking":"reason"},
                    "prompt_eval_count":12,
                    "prompt_eval_cached_count":5,
                    "eval_count":0
                }"#,
                ),
            )
            .unwrap();
        assert_eq!(response.text, "answer");
        assert_eq!(response.reasoning_text.as_deref(), Some("reason"));
        let usage = response.usage.unwrap();
        assert_eq!(usage.input_tokens, 7);
        assert_eq!(usage.cache_read_tokens, 5);
        assert_eq!(usage.output_tokens, 0);

        let mut usage = TokenCounts::default();
        usage.update(&decode(
            r#"{"done":true,"prompt_eval_count":0,"eval_count":0}"#,
        ));
        let usage = usage.into_completion().unwrap();
        assert_eq!(
            (usage.requests, usage.input_tokens, usage.output_tokens),
            (1, 0, 0)
        );
    }

    #[tokio::test]
    async fn ollama_applies_request_body_patch_and_headers() {
        let (base_url, server) = crate::provider::gemini::protocol::spawn_mock_server(
            "HTTP/1.1 200 OK",
            "Content-Type: application/json\r\n",
            r#"{"done":true,"message":{"content":"answer"},"prompt_eval_count":1,"eval_count":1}"#,
        )
        .await;
        let adapter = OllamaAdapter::new_managed_with_options(
            "ollama-test",
            reqwest::Client::new(),
            crate::test_support::no_auth(),
            base_url,
            "example",
            &Default::default(),
        );
        let request: CompletionRequest = serde_json::from_value(json!({
            "model": "example",
            "messages": [{"role":"user","parts":[{"type":"text","text":"hi"}]}],
            "request_override": {
                "body_patch": {"keep_alive": "5m", "options": {"temperature": 0.1}},
                "headers": {"x-request-test": "yes"}
            }
        }))
        .unwrap();
        let response = adapter.complete(request).await.unwrap();
        assert_eq!(response.text, "answer");
        let captured = server.await.unwrap();
        assert!(
            captured
                .to_ascii_lowercase()
                .contains("x-request-test: yes"),
            "captured request missing request header: {captured}"
        );
        let body = captured.split("\r\n\r\n").nth(1).unwrap();
        let body: Value = serde_json::from_str(body).unwrap();
        assert_eq!(body["keep_alive"], "5m");
        assert_eq!(body["options"]["temperature"], 0.1);
        assert_eq!(body["model"], "example");
    }

    #[test]
    fn ollama_replays_parallel_history_with_native_reasoning_images_and_tool_results() {
        let adapter = adapter();
        let request: CompletionRequest = serde_json::from_value(json!({
            "model": "gpt-oss:20b",
            "thinking": {"type": "effort", "effort": "xhigh"},
            "response_format": {"type": "json_schema", "name": "result", "schema": {"type": "object"}},
            "request_override": {"body_patch": {"options": {"num_ctx": 8192}}},
            "messages": [
                {"role":"assistant","parts":[
                    {"type":"reasoning","text":"reason"},
                    {"type":"text","text":"visible"},
                    {"type":"tool_call","id":"call-1","function":"tools_call","arguments_json":"{\"x\":1}"},
                    {"type":"tool_result","tool_call_id":"call-1","function":"tools_call","output_json":"{\"result\":1}"},
                    {"type":"tool_call","id":"call-2","function":"tools_call","arguments_json":"\"{\\\"y\\\":2}\""},
                    {"type":"tool_result","tool_call_id":"call-2","function":"tools_call","output_json":"{\"result\":2}"}
                ]},
                {"role":"user","parts":[
                    {"type":"attachment","attachment":{
                        "kind":"file","mime":"text/plain","source":{"type":"local_path","path":"docs/note.txt"}
                    }},
                    {"type":"attachment","attachment":{
                        "kind":"image","mime":"image/png","source":{"type":"data_url","url":"data:image/png;base64,iVBORw0KGgo="}
                    }}
                ]}
            ]
        })).unwrap();
        let body = serde_json::to_value(adapter.to_chat_request(&request, true).unwrap()).unwrap();
        assert_eq!(body["stream"], true);
        assert_eq!(body["think"], "high");
        assert_eq!(body["format"], json!({"type": "object"}));
        assert_eq!(body["options"]["num_ctx"], 8192);
        let messages = body["messages"].as_array().unwrap();
        assert_eq!(messages.len(), 4);
        assert_eq!(messages[0]["content"], "visible");
        assert_eq!(messages[0]["thinking"], "reason");
        assert_eq!(
            messages[0]["tool_calls"],
            json!([
                {"id":"call-1","function":{"name":"tools_call","arguments":{"x":1}}},
                {"id":"call-2","function":{"name":"tools_call","arguments":{"y":2}}}
            ])
        );
        assert_eq!(
            messages[1],
            json!({
                "role":"tool","tool_name":"tools_call","tool_call_id":"call-1","content":"{\"result\":1}"
            })
        );
        assert_eq!(messages[2]["tool_call_id"], "call-2");
        assert!(
            messages[3]["content"]
                .as_str()
                .unwrap()
                .contains("docs/note.txt")
        );
        assert_eq!(messages[3]["images"], json!(["iVBORw0KGgo="]));
    }

    #[test]
    fn ollama_tool_call_snapshots_use_native_ids_and_positional_fallback() {
        let message: ChatMessageResponse = serde_json::from_value(json!({
            "tool_calls": [
                {"id":"native","function":{"index":0,"name":"tools_call","arguments":"{\"x\":1}"}},
                {"function":{"index":0,"name":"tools_call","arguments":{"y":2}}}
            ]
        }))
        .unwrap();
        let calls = parse_tool_calls("ollama-test", message.tool_calls, &mut 0).unwrap();
        assert_eq!((&*calls[0].key, &*calls[0].id), ("id:native", "native"));
        assert_eq!(calls[0].arguments_json, r#"{"x":1}"#);
        assert_eq!(
            (&*calls[1].key, &*calls[1].id),
            ("fallback:0", "ollama-call-fallback-0")
        );
        assert!(tool_arguments(json!("[]")).is_err());
    }

    #[test]
    fn ollama_assigns_distinct_fallbacks_across_chunks_and_reconciles_wire_identities() {
        let mut snapshots = ToolSnapshots::default();
        let mut budget = sse::StreamAccumulatorBudget::new(10_000, 10);
        let mut update = |anonymous_name, indexed_value| {
            let message: ChatMessageResponse = serde_json::from_value(json!({"tool_calls":[
                {"function":{"name":anonymous_name,"arguments":{"x":1}}},
                {"id":"wire-id","function":{"name":"known_id","arguments":{}}},
                {"function":{"index":0,"name":"known_index","arguments":{"x":indexed_value}}},
            ]}))
            .unwrap();
            snapshots
                .update("ollama-test", message.tool_calls, &mut budget)
                .unwrap()
        };
        let first = update("first", 1);
        let second = update("second", 1);
        let third = update("second", 2);
        fn keys(calls: &[ParsedToolCall]) -> Vec<(&str, &str, &str, &str)> {
            calls
                .iter()
                .map(|call| {
                    (
                        call.key.as_str(),
                        call.id.as_str(),
                        call.name.as_str(),
                        call.arguments_json.as_str(),
                    )
                })
                .collect()
        }
        assert_eq!(
            keys(&first),
            [
                (
                    "fallback:0",
                    "ollama-call-fallback-0",
                    "first",
                    r#"{"x":1}"#
                ),
                ("id:wire-id", "wire-id", "known_id", "{}"),
                ("idx:0", "ollama-call-0", "known_index", r#"{"x":1}"#),
            ]
        );
        assert_eq!(
            keys(&second),
            [(
                "fallback:1",
                "ollama-call-fallback-1",
                "second",
                r#"{"x":1}"#
            ),]
        );
        assert_eq!(
            keys(&third),
            [
                (
                    "fallback:2",
                    "ollama-call-fallback-2",
                    "second",
                    r#"{"x":1}"#
                ),
                ("idx:0", "ollama-call-0", "known_index", r#"{"x":2}"#),
            ]
        );
        assert!(snapshots.saw_call());
    }

    #[test]
    fn ollama_show_enrichment_is_reused_only_for_the_same_digest() {
        let adapter = adapter();
        let tags = |digest| {
            serde_json::from_value::<TagsResponse>(json!({
                "models":[{"model":"example:latest","digest":digest}]
            }))
            .unwrap()
            .models
        };
        let (_, _, cached) = adapter.show_cache_entries(tags("digest-a")).pop().unwrap();
        let show: ShowResponse = serde_json::from_value(json!({
            "capabilities": ["completion","vision","tools","thinking"],
            "model_info": {
                "general.architecture": "gemma",
                "gemma.context_length": 16384,
                "clip.context_length": 32768
            }
        }))
        .unwrap();
        assert!(cached.set(Arc::new(show.into_model_info())).is_ok());

        let model = ModelId::new("example");
        let capabilities = adapter.model_capabilities(&model);
        assert!(capabilities.image_input.is_supported());
        assert!(capabilities.tool_calling.is_supported());
        assert!(capabilities.reasoning.is_supported());
        assert_eq!(
            adapter.model_metadata(&model).limits.context_window_tokens,
            Some(16384)
        );
        let (_, _, same_digest) = adapter.show_cache_entries(tags("digest-a")).pop().unwrap();
        assert!(Arc::ptr_eq(&cached, &same_digest));
        let (_, _, new_digest) = adapter.show_cache_entries(tags("digest-b")).pop().unwrap();
        assert!(new_digest.get().is_none());
        assert!(adapter.cached_model_info(&model).is_none());
    }
}
