use agena_domain::Role;
use agena_domain::*;
use agena_provider::{
    CompletionFinishReason, CompletionToolCall, CompletionUsage, OllamaChatMessage,
    OllamaChatRequest, OllamaChatResponse, OllamaFunctionDefinition, OllamaOptions,
    OllamaRequestFunctionCall, OllamaRequestToolCall, OllamaTagsResponse, OllamaToolCall,
    OllamaToolDefinition, StreamResumePolicy, ollama_usage_to_completion,
};
use async_trait::async_trait;
use futures_core::Stream;
use futures_util::StreamExt;

use crate::{
    ProviderError,
    provider::{CompletionResponse, ModelRuntime, sse, utils, wire_message},
};
use agena_provider::CompletionRequest;
use agena_provider::CompletionStreamEvent;

const ADAPTER_KIND: &str = "ollama";

#[derive(Clone)]
/// Adapter for Ollama.
pub struct OllamaAdapter {
    id: String,
    client: reqwest::Client,
    base_url: String,
    default_model: ModelId,
}

impl OllamaAdapter {
    pub fn new(
        id: impl Into<String>,
        client: reqwest::Client,
        base_url: impl Into<String>,
        default_model: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            client,
            base_url: utils::normalize_base_url(base_url.into().as_str()),
            default_model: ModelId::new(default_model),
        }
    }

    fn tags_endpoint(&self) -> String {
        format!("{}/api/tags", self.base_url)
    }

    fn chat_endpoint(&self) -> String {
        format!("{}/api/chat", self.base_url)
    }

    fn to_chat_request(
        &self,
        request: &CompletionRequest,
        stream: bool,
    ) -> Result<OllamaChatRequest, ProviderError> {
        Ok(OllamaChatRequest {
            model: request.model.to_string(),
            messages: to_ollama_messages(request)?,
            tools: (!request.tool_api_functions.is_empty())
                .then(|| tools_to_ollama_definitions(&request.tool_api_functions)),
            stream,
            options: OllamaOptions {
                temperature: request.temperature,
                num_predict: request.max_output_tokens,
                stop: request.stop_sequences.clone(),
                top_p: request.top_p,
                top_k: request.top_k,
                seed: request.seed,
            },
            think: None,
            format: None,
        })
    }

    fn parse_models(&self, payload: OllamaTagsResponse) -> Vec<Model> {
        payload
            .models
            .into_iter()
            .filter_map(|model| {
                let id = model.model.or(model.name)?;
                let model_id = ModelId::new(id.clone());
                let metadata = self.model_metadata(&model_id);
                let capabilities = self.model_capabilities(&model_id);
                let entry = Model {
                    provider_id: ProviderId::new(self.id.clone()),
                    adapter_id: None,
                    id: ModelId::new(id),
                    catalog_model_id: None,
                    display_name: None,
                    native_compaction: true,
                    capabilities,
                    metadata,
                    thinking_modes: Vec::new(),
                    speed_modes: std::collections::BTreeMap::new(),
                };
                if let Some(details) = model.details
                    && let Some(family) = details.family.filter(|value| !value.trim().is_empty())
                {
                    return Some(Model {
                        display_name: Some(family),
                        ..entry
                    });
                }
                Some(entry)
            })
            .collect()
    }

    fn completion_from_response(
        &self,
        fallback_model: &ModelId,
        response: OllamaChatResponse,
    ) -> Result<CompletionResponse, ProviderError> {
        let usage = ollama_usage_to_completion(&response);
        let message = response.message.unwrap_or_default();
        let text = message.content.unwrap_or_default();
        let tool_calls = parse_tool_calls(self.id.as_str(), message.tool_calls)?;
        let finish_reason = CompletionFinishReason::normalize_with_tool_calls(
            CompletionFinishReason::from_provider(response.done_reason.as_deref()),
            !tool_calls.is_empty(),
        );

        if text.is_empty() && tool_calls.is_empty() && finish_reason.is_none() && !response.done {
            return Err(ProviderError::Provider(format!(
                "{} returned empty chat payload without finish reason",
                self.id
            )));
        }

        Ok(CompletionResponse {
            provider_id: ProviderId::new(self.id.clone()),
            model: ModelId::new(response.model.unwrap_or_else(|| fallback_model.to_string())),
            text,
            reasoning_text: None,
            finish_reason,
            tool_calls,
            usage,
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

    fn capability_family(&self) -> Option<agena_provider::CapabilityFamily> {
        Some(agena_provider::CapabilityFamily::OpenAiCompatible)
    }

    fn validate_media_inputs_for_adapter(
        &self,
        _: Option<&agena_domain::AdapterId>,
        _: &ModelId,
        attachments: &[agena_domain::AttachmentItem],
    ) -> Result<(), ProviderError> {
        if attachments.iter().any(|item| {
            !matches!(
                item.source,
                agena_domain::AttachmentSource::LocalPath { .. }
                    // Already-degraded history is delivered as a textual
                    // notice, not as media, so it never reaches this adapter
                    // as an undeliverable attachment.
                    | agena_domain::AttachmentSource::Unavailable { .. }
            )
        }) {
            return Err(ProviderError::Config("This Ollama adapter currently sends text messages only and cannot deliver media attachments. Use fs.read for text or a configured multimodal adapter; no media content was sent.".into()));
        }
        Ok(())
    }

    fn stream_resume_policy(&self) -> StreamResumePolicy {
        StreamResumePolicy::ReplaySafePrefix
    }

    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        let endpoint = self.tags_endpoint();
        utils::adapter_log_http_request_prepared(
            self.id.as_str(),
            ADAPTER_KIND,
            "list_models",
            "GET",
            endpoint.as_str(),
            std::iter::empty::<(&str, &str)>(),
            None,
        );
        let response = self
            .client
            .get(endpoint.as_str())
            .header(reqwest::header::USER_AGENT, agena_domain::AGENA_USER_AGENT)
            .send()
            .await?;
        let payload: OllamaTagsResponse = utils::parse_json_response_logged(
            self.id.as_str(),
            ADAPTER_KIND,
            "list_models",
            response,
        )
        .await?;
        Ok(self.parse_models(payload))
    }

    async fn complete(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        let fallback_model = request.model.clone();
        let adapter = self.clone();
        let body_json = utils::prepare_request_with(move || {
            let body = adapter.to_chat_request(&request, false)?;
            let body_json = utils::prepare_request_body_sync(&body, &Default::default())?;
            Ok(body_json)
        })
        .await?;
        let endpoint = self.chat_endpoint();
        utils::adapter_log_http_request_prepared(
            self.id.as_str(),
            ADAPTER_KIND,
            "complete.chat",
            "POST",
            endpoint.as_str(),
            [(reqwest::header::CONTENT_TYPE.as_str(), "application/json")],
            Some(&body_json),
        );
        let response = utils::send_request_builder(
            self.id.as_str(),
            self.client
                .post(endpoint.as_str())
                .header(reqwest::header::USER_AGENT, agena_domain::AGENA_USER_AGENT)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body_json.bytes()),
        )
        .await?;
        let payload: OllamaChatResponse = utils::parse_json_response_logged(
            self.id.as_str(),
            ADAPTER_KIND,
            "complete.chat",
            response,
        )
        .await?;
        self.completion_from_response(&fallback_model, payload)
    }

    async fn complete_stream(
        &self,
        request: CompletionRequest,
    ) -> Result<
        std::pin::Pin<Box<dyn Stream<Item = Result<CompletionStreamEvent, ProviderError>> + Send>>,
        ProviderError,
    > {
        let adapter = self.clone();
        let (request, body_json) = utils::prepare_request_with(move || {
            let body = adapter.to_chat_request(&request, true)?;
            let body_json = utils::prepare_request_body_sync(&body, &Default::default())?;
            Ok((request, body_json))
        })
        .await?;
        let endpoint = self.chat_endpoint();
        utils::adapter_log_http_request_prepared(
            self.id.as_str(),
            ADAPTER_KIND,
            "complete_stream.chat",
            "POST",
            endpoint.as_str(),
            [(reqwest::header::CONTENT_TYPE.as_str(), "application/json")],
            Some(&body_json),
        );
        let response = utils::send_request_builder(
            self.id.as_str(),
            self.client
                .post(endpoint.as_str())
                .header(reqwest::header::USER_AGENT, agena_domain::AGENA_USER_AGENT)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body_json.bytes()),
        )
        .await?;
        if !response.status().is_success() {
            return Err(utils::http_status_error_from_response_logged(
                self.id.as_str(),
                ADAPTER_KIND,
                "complete_stream.chat",
                response,
            )
            .await);
        }

        utils::adapter_log_http_response_open(
            self.id.as_str(),
            ADAPTER_KIND,
            "complete_stream.chat",
            response.status(),
            response.headers(),
        );
        let mut events = sse::json_lines(response);
        let provider_id = ProviderId::new(self.id.clone());
        let model_name = request.model.clone();
        let provider_label = self.id.clone();

        let stream = async_stream::try_stream! {
            let mut finish_reason: Option<String> = None;
            let mut usage: Option<CompletionUsage> = None;
            let mut emitted_content = false;
            let mut stream_tool_call_seen = false;
            let mut completed = false;
            let mut next_tool_call_index = 0usize;

            while let Some(event) = events.next().await {
                let event = event
                    .map_err(|err| utils::json_stream_error(provider_label.as_str(), err))?;
                utils::adapter_log_stream_event(
                    provider_label.as_str(),
                    ADAPTER_KIND,
                    "complete_stream.chat",
                    &event,
                );
                let chunk: OllamaChatResponse = utils::parse_json_value(
                    provider_label.as_str(),
                    "chat stream chunk",
                    event,
                )?;

                if finish_reason.is_none() {
                    finish_reason = utils::normalize_optional_text(chunk.done_reason.clone());
                }
                    usage = ollama_usage_to_completion(&chunk).or(usage);
                let chunk_model = chunk.model.clone();

                if let Some(message) = chunk.message {
                    if let Some(delta) = message.content.filter(|value| !value.is_empty()) {
                        emitted_content = true;
                        yield CompletionStreamEvent::TextDelta {
                            provider_id: provider_id.clone(),
                            model: model_name.clone(),
                            delta,
                        };
                    }

                    let tool_calls = parse_stream_tool_calls(
                        provider_label.as_str(),
                        message.tool_calls,
                        next_tool_call_index,
                    )?;
                    next_tool_call_index += tool_calls.len();
                    for (index, tool_call) in tool_calls {
                        emitted_content = true;
                        stream_tool_call_seen = true;
                        yield CompletionStreamEvent::ToolCallDelta {
                            provider_id: provider_id.clone(),
                            model: model_name.clone(),
                            stream_key: format!("idx:{index}"),
                            id: tool_call.id,
                            name: tool_call.name,
                            arguments_delta: tool_call.arguments_json,
                        };
                    }
                }

                if chunk.done {
                    yield CompletionStreamEvent::Completed {
                        provider_id: provider_id.clone(),
                        model: ModelId::new(chunk_model.unwrap_or_else(|| model_name.to_string())),
                        finish_reason: CompletionFinishReason::normalize_with_tool_calls(
                            CompletionFinishReason::from_provider(finish_reason.as_deref()),
                            stream_tool_call_seen,
                        ),
                        usage: usage.clone(),
                        provider_metadata: None,
                        end_turn: None,
                    };
                    completed = true;
                    break;
                }
            }

            if !completed {
                Err::<(), ProviderError>(ProviderError::Provider(format!(
                    "Ollama stream ended before done=true (received_content={emitted_content}); partial output is not a completed reply"
                )))?;
            }
        };

        Ok(Box::pin(stream))
    }
}

struct ParsedToolCall {
    id: Option<String>,
    name: Option<String>,
    arguments_json: String,
}

fn to_ollama_messages(
    request: &CompletionRequest,
) -> Result<Vec<OllamaChatMessage>, ProviderError> {
    let mut messages = Vec::new();
    if let Some(system) = request
        .system
        .as_ref()
        .filter(|value| !value.trim().is_empty())
    {
        messages.push(OllamaChatMessage {
            role: "system".to_owned(),
            content: system.clone(),
            tool_calls: Vec::new(),
            ..OllamaChatMessage::default()
        });
    }
    for run in &request.turns {
        // Ollama requires prior function calls in a native assistant
        // tool_calls field, followed by distinct tool-role result messages.
        // A lossy text projection used to hide the actual output and only
        // preserve placeholder markers, making multi-round tools unusable.
        let mut plain = String::new();
        let role = role_name(run.role);
        for part in wire_message::project(run) {
            match part {
                wire_message::WirePart::ToolCall {
                    function,
                    arguments_json,
                    ..
                } => {
                    if !plain.trim().is_empty() {
                        messages.push(OllamaChatMessage {
                            role: role.to_owned(),
                            content: std::mem::take(&mut plain),
                            tool_calls: Vec::new(),
                            ..OllamaChatMessage::default()
                        });
                    }
                    let arguments = serde_json::from_str(&arguments_json).map_err(|error| {
                        ProviderError::Provider(format!(
                            "invalid tool arguments when replaying Ollama assistant history: {error}"
                        ))
                    })?;
                    messages.push(OllamaChatMessage {
                        role: "assistant".to_owned(),
                        content: String::new(),
                        tool_calls: vec![OllamaRequestToolCall {
                            function: OllamaRequestFunctionCall {
                                name: function.function_name().to_owned(),
                                arguments,
                            },
                        }],
                        ..OllamaChatMessage::default()
                    });
                }
                wire_message::WirePart::ToolResult {
                    tool_call_id,
                    output_json,
                    ..
                } => {
                    if !plain.trim().is_empty() {
                        messages.push(OllamaChatMessage {
                            role: role.to_owned(),
                            content: std::mem::take(&mut plain),
                            tool_calls: Vec::new(),
                            ..OllamaChatMessage::default()
                        });
                    }
                    messages.push(OllamaChatMessage {
                        role: "tool".to_owned(),
                        content: format!("tool_call_id={tool_call_id}\n{output_json}"),
                        tool_calls: Vec::new(),
                        ..OllamaChatMessage::default()
                    });
                }
                other => plain.push_str(&other.as_text_lossy()),
            }
        }
        if !plain.trim().is_empty() {
            messages.push(OllamaChatMessage {
                role: role.to_owned(),
                content: plain,
                tool_calls: Vec::new(),
                ..OllamaChatMessage::default()
            });
        }
    }
    Ok(messages)
}

fn role_name(role: Role) -> &'static str {
    match role {
        Role::User => "user",
        Role::Assistant => "assistant",
        Role::System => "system",
        Role::Tool => "tool",
    }
}

fn tools_to_ollama_definitions(
    tools: &[agena_provider::ToolApiDefinition],
) -> Vec<OllamaToolDefinition> {
    tools
        .iter()
        .cloned()
        .map(|tool| OllamaToolDefinition {
            kind: "function",
            function: OllamaFunctionDefinition {
                name: tool.name,
                description: tool.description,
                parameters: tool.input_schema,
            },
        })
        .collect()
}

fn parse_tool_calls(
    provider_id: &str,
    calls: Vec<OllamaToolCall>,
) -> Result<Vec<CompletionToolCall>, ProviderError> {
    calls
        .into_iter()
        .enumerate()
        .map(|(index, call)| {
            let name = call
                .function
                .name
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| {
                    ProviderError::Provider(format!(
                        "{provider_id} returned tool call without function.name"
                    ))
                })?;
            let arguments_json =
                serde_json::to_string(&call.function.arguments).map_err(|err| {
                    ProviderError::Provider(format!(
                        "{provider_id} returned invalid tool call arguments: {err}"
                    ))
                })?;
            Ok(CompletionToolCall::Function {
                id: format!("ollama-call-{index}"),
                name,
                arguments_json,
            })
        })
        .collect()
}

fn parse_stream_tool_calls(
    provider_id: &str,
    calls: Vec<OllamaToolCall>,
    start_index: usize,
) -> Result<Vec<(usize, ParsedToolCall)>, ProviderError> {
    calls
        .into_iter()
        .enumerate()
        .map(|(offset, call)| {
            let index = start_index + offset;
            let name = call
                .function
                .name
                .filter(|value| !value.trim().is_empty())
                .ok_or_else(|| {
                    ProviderError::Provider(format!(
                        "{provider_id} returned stream tool call without function.name"
                    ))
                })?;
            let arguments_json =
                serde_json::to_string(&call.function.arguments).map_err(|err| {
                    ProviderError::Provider(format!(
                        "{provider_id} returned invalid stream tool call arguments: {err}"
                    ))
                })?;
            Ok((
                index,
                ParsedToolCall {
                    id: Some(format!("ollama-call-{index}")),
                    name: Some(name),
                    arguments_json,
                },
            ))
        })
        .collect()
}
