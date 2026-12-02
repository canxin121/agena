use std::collections::BTreeMap;

use agena_domain::{ModelId, ProviderId};
use agena_provider::{
    CompletionInputRun, CompletionResponse, CompletionStreamEvent, CompletionToolCall,
    CompletionUsage,
};
use agena_provider_bedrock_streaming::{
    BedrockConverseContentBlockDelta as Delta, BedrockConverseContentBlockStart as Start,
    BedrockConverseReasoningDelta, BedrockConverseStreamEvent as Event,
    BedrockConverseStreamMetadata, BedrockConverseTokenUsage,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::provider::utils;

use super::super::{
    PROVIDER_ID, ProviderError, bedrock_finish_reason,
    errors::{malformed_response, service_stream_error},
    native_stream::{NativeToolCalls, text_event},
};

const CONTENT_BLOCK_INDEX: &str = "bedrock_content_block_index";

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) enum ConverseReasoning {
    ReasoningText {
        text: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        signature: Option<String>,
    },
    RedactedContent(String),
}

impl ConverseReasoning {
    fn into_replay_value(self, index: usize) -> Option<Value> {
        // The runtime already persists Anthropic's signed and redacted thinking
        // blocks. Converse uses the same data in a different wire envelope.
        match self {
            Self::ReasoningText {
                text,
                signature: Some(signature),
            } if !signature.trim().is_empty() => Some(
                json!({"type": "thinking", "thinking": text, "signature": signature, CONTENT_BLOCK_INDEX: index}),
            ),
            Self::RedactedContent(data) if !data.is_empty() => {
                Some(json!({"type": "redacted_thinking", "data": data, CONTENT_BLOCK_INDEX: index}))
            }
            _ => None,
        }
    }
}

pub(super) fn reasoning_from_history(
    run: &CompletionInputRun,
) -> Vec<(Option<usize>, ConverseReasoning)> {
    if run.role != agena_domain::Role::Assistant {
        return Vec::new();
    }
    run.provider_state
        .anthropic_thinking_blocks
        .iter()
        .filter_map(|block| {
            let index = block
                .get(CONTENT_BLOCK_INDEX)
                .and_then(Value::as_u64)
                .and_then(|index| usize::try_from(index).ok());
            let reasoning = match block.get("type")?.as_str()? {
                "thinking" => ConverseReasoning::ReasoningText {
                    text: block
                        .get("thinking")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    signature: Some(
                        block
                            .get("signature")?
                            .as_str()
                            .filter(|s| !s.trim().is_empty())?
                            .to_owned(),
                    ),
                },
                "redacted_thinking" => ConverseReasoning::RedactedContent(
                    block
                        .get("data")?
                        .as_str()
                        .filter(|s| !s.is_empty())?
                        .to_owned(),
                ),
                _ => return None,
            };
            Some((index, reasoning))
        })
        .collect()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ConverseResponse {
    output: ConverseOutput,
    stop_reason: String,
    #[serde(flatten)]
    metadata: ConverseMetadata,
}

#[derive(Deserialize)]
struct ConverseOutput {
    message: ConverseOutputMessage,
}

#[derive(Deserialize)]
struct ConverseOutputMessage {
    role: String,
    content: Vec<ConverseOutputBlock>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConverseOutputBlock {
    text: Option<String>,
    tool_use: Option<ConverseToolUse>,
    reasoning_content: Option<ConverseReasoning>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConverseToolUse {
    tool_use_id: String,
    name: String,
    #[serde(default = "empty_tool_input")]
    input: Value,
}

fn empty_tool_input() -> Value {
    json!({})
}

impl ConverseResponse {
    pub(super) fn into_completion(
        self,
        model: ModelId,
    ) -> Result<CompletionResponse, ProviderError> {
        let message = self.output.message;
        validate_role(&message.role)?;
        let mut text = String::new();
        let mut reasoning_text = String::new();
        let mut thinking = Vec::new();
        let mut tool_calls = Vec::new();
        for (index, block) in message.content.into_iter().enumerate() {
            if let Some(delta) = block.text {
                text.push_str(&delta);
            }
            if let Some(tool) = block.tool_use {
                let id =
                    utils::normalize_optional_text(Some(tool.tool_use_id)).ok_or_else(|| {
                        malformed_response("Bedrock Converse tool use is missing its ID")
                    })?;
                let name = utils::optional_non_empty(Some(tool.name)).ok_or_else(|| {
                    malformed_response("Bedrock Converse tool use is missing its name")
                })?;
                tool_calls.push(CompletionToolCall::Function {
                    id,
                    name,
                    arguments_json: tool.input.to_string(),
                });
            }
            if let Some(reasoning) = block.reasoning_content {
                if let ConverseReasoning::ReasoningText { text, .. } = &reasoning {
                    reasoning_text.push_str(text);
                }
                thinking.extend(reasoning.into_replay_value(index));
            }
        }
        let usage = self
            .metadata
            .usage
            .as_ref()
            .map(ConverseUsage::completion_usage);
        Ok(CompletionResponse {
            provider_id: ProviderId::new(PROVIDER_ID),
            model,
            text,
            reasoning_text: (!reasoning_text.is_empty()).then_some(reasoning_text),
            finish_reason: bedrock_finish_reason(Some(&self.stop_reason)),
            tool_calls,
            usage,
            provider_metadata: Some(self.metadata.into_provider_metadata(thinking)),
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ConverseMetadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<ConverseUsage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    metrics: Option<ConverseMetrics>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trace: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    performance_config: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    service_tier: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    additional_model_response_fields: Option<Value>,
}

impl ConverseMetadata {
    fn into_provider_metadata(self, thinking: Vec<Value>) -> Value {
        let mut metadata = json!({"bedrock": self});
        if !thinking.is_empty() {
            metadata["anthropic_thinking_blocks"] = Value::Array(thinking);
        }
        metadata
    }
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ConverseMetrics {
    latency_ms: u64,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct ConverseUsage {
    input_tokens: u64,
    output_tokens: u64,
    total_tokens: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_read_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_write_input_tokens: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_details: Option<Value>,
}

impl ConverseUsage {
    fn completion_usage(&self) -> CompletionUsage {
        let mut usage = CompletionUsage {
            requests: 1,
            // Bedrock reports cache reads and writes outside inputTokens.
            input_tokens: self.input_tokens,
            output_tokens: self.output_tokens,
            cache_read_tokens: self.cache_read_input_tokens.unwrap_or_default(),
            ..CompletionUsage::default()
        };
        let mut writes = 0_u64;
        if let Some(details) = self.cache_details.as_ref().and_then(Value::as_array) {
            for detail in details {
                let count = detail["inputTokens"].as_u64().unwrap_or_default();
                writes = writes.saturating_add(count);
                let counter = match detail["ttl"].as_str() {
                    Some("5m") => &mut usage.cache_write_5m_tokens,
                    Some("30m") => &mut usage.cache_write_30m_tokens,
                    Some("1h") => &mut usage.cache_write_1h_tokens,
                    Some("12h") => &mut usage.cache_write_12h_tokens,
                    _ => continue,
                };
                *counter = counter.saturating_add(count);
            }
        }
        usage.cache_write_tokens = self.cache_write_input_tokens.unwrap_or(writes);
        usage.other_tokens = self.total_tokens.saturating_sub(usage.own_total_tokens());
        usage
    }
}

impl From<BedrockConverseTokenUsage> for ConverseUsage {
    fn from(usage: BedrockConverseTokenUsage) -> Self {
        Self {
            input_tokens: usage.input_tokens,
            output_tokens: usage.output_tokens,
            total_tokens: usage.total_tokens,
            cache_read_input_tokens: usage.cache_read_input_tokens,
            cache_write_input_tokens: usage.cache_write_input_tokens,
            cache_details: usage.cache_details,
        }
    }
}

pub(super) struct ConverseStream {
    model: ModelId,
    tools: NativeToolCalls,
    reasoning: BTreeMap<usize, ReasoningBlock>,
    started: bool,
    stop_reason: Option<String>,
    metadata: Option<Box<BedrockConverseStreamMetadata>>,
    additional_model_response_fields: Option<Value>,
}

impl ConverseStream {
    pub(super) fn new(model: ModelId) -> Self {
        Self {
            model,
            tools: NativeToolCalls::default(),
            reasoning: BTreeMap::new(),
            started: false,
            stop_reason: None,
            metadata: None,
            additional_model_response_fields: None,
        }
    }

    pub(super) fn apply(
        &mut self,
        event: Event,
        static_credentials: bool,
    ) -> Result<Option<CompletionStreamEvent>, ProviderError> {
        if !matches!(event, Event::MessageStart { .. } | Event::ServiceError(_)) && !self.started {
            return Err(malformed_response(
                "Bedrock ConverseStream returned content before messageStart",
            ));
        }
        let event = match event {
            Event::MessageStart { role } => {
                validate_role(&role)?;
                self.started = true;
                None
            }
            Event::ContentBlockStart { index, start } => match start {
                Start::ToolUse {
                    tool_use_id, name, ..
                } => {
                    Some(
                        self.tools
                            .start(&self.model, index, tool_use_id, name, String::new())?,
                    )
                }
                Start::Other(_) => None,
            },
            Event::ContentBlockDelta { index, delta } => match delta {
                Delta::Text(text) if !text.is_empty() => Some(text_event(&self.model, text, false)),
                Delta::ToolUse { input } if !input.is_empty() => {
                    Some(self.tools.delta(&self.model, index, input)?)
                }
                Delta::ReasoningContent(delta) => {
                    let text = self.reasoning.entry(index).or_default().append(delta);
                    text.filter(|text| !text.is_empty())
                        .map(|text| text_event(&self.model, text, true))
                }
                _ => None,
            },
            Event::ContentBlockStop { index } => self.tools.stop(&self.model, index),
            Event::MessageStop {
                stop_reason,
                additional_model_response_fields,
            } => {
                self.tools.require_closed()?;
                self.stop_reason = Some(stop_reason);
                self.additional_model_response_fields = additional_model_response_fields;
                None
            }
            Event::Metadata(metadata) => {
                self.metadata = Some(metadata);
                None
            }
            Event::ServiceError(error) => {
                return Err(service_stream_error(&error, static_credentials));
            }
        };
        Ok(event)
    }

    pub(super) fn has_metadata(&self) -> bool {
        self.metadata.is_some()
    }

    pub(super) fn finish(self) -> Result<CompletionStreamEvent, ProviderError> {
        utils::require_terminal_stream_event(
            PROVIDER_ID,
            "Bedrock ConverseStream messageStop",
            self.stop_reason.is_some(),
        )?;
        utils::require_terminal_stream_event(
            PROVIDER_ID,
            "Bedrock ConverseStream metadata",
            self.metadata.is_some(),
        )?;

        let metadata = *self.metadata.expect("terminal metadata was checked");
        let raw_usage: ConverseUsage = metadata.usage.into();
        let usage = raw_usage.completion_usage();
        let metadata = ConverseMetadata {
            usage: Some(raw_usage),
            metrics: Some(ConverseMetrics {
                latency_ms: metadata.latency_ms,
            }),
            trace: metadata.trace,
            performance_config: metadata.performance_config,
            service_tier: metadata.service_tier,
            additional_model_response_fields: self.additional_model_response_fields,
        };
        let thinking = self
            .reasoning
            .into_iter()
            .flat_map(|(index, block)| block.into_replay_values(index))
            .collect();
        Ok(CompletionStreamEvent::Completed {
            provider_id: ProviderId::new(PROVIDER_ID),
            model: self.model,
            finish_reason: bedrock_finish_reason(self.stop_reason.as_deref()),
            usage: Some(usage),
            provider_metadata: Some(metadata.into_provider_metadata(thinking)),
            end_turn: None,
        })
    }
}

#[derive(Default)]
struct ReasoningBlock {
    text: String,
    signature: String,
    redacted: Vec<u8>,
}

impl ReasoningBlock {
    fn append(&mut self, delta: BedrockConverseReasoningDelta) -> Option<String> {
        if let Some(text) = &delta.text {
            self.text.push_str(text);
        }
        if let Some(signature) = delta.signature {
            self.signature.push_str(&signature);
        }
        if let Some(redacted) = delta.redacted_content {
            self.redacted.extend_from_slice(&redacted);
        }
        delta.text
    }

    fn into_replay_values(self, index: usize) -> impl Iterator<Item = Value> {
        let signed = ConverseReasoning::ReasoningText {
            text: self.text,
            signature: Some(self.signature),
        };
        let redacted = ConverseReasoning::RedactedContent(encode_base64(&self.redacted));
        [signed, redacted]
            .into_iter()
            .filter_map(move |block| block.into_replay_value(index))
    }
}

fn validate_role(role: &str) -> Result<(), ProviderError> {
    if role == "assistant" {
        Ok(())
    } else {
        Err(malformed_response(
            "Bedrock Converse returned a message with a role other than assistant",
        ))
    }
}

// The decoder yields raw bytes. Convert the reassembled opaque block to the
// padded RFC 4648 representation required by the Converse JSON API.
fn encode_base64(bytes: &[u8]) -> String {
    const ALPHABET: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut result = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let a = chunk[0];
        let b = chunk.get(1).copied().unwrap_or_default();
        let c = chunk.get(2).copied().unwrap_or_default();
        result.push(char::from(ALPHABET[(a >> 2) as usize]));
        result.push(char::from(ALPHABET[(((a & 3) << 4) | (b >> 4)) as usize]));
        result.push(if chunk.len() >= 2 {
            char::from(ALPHABET[(((b & 15) << 2) | (c >> 6)) as usize])
        } else {
            '='
        });
        result.push(if chunk.len() == 3 {
            char::from(ALPHABET[(c & 63) as usize])
        } else {
            '='
        });
    }
    result
}

pub(super) fn completion_events(
    response: CompletionResponse,
) -> impl Iterator<Item = CompletionStreamEvent> {
    let CompletionResponse {
        provider_id,
        model,
        text,
        reasoning_text,
        finish_reason,
        tool_calls,
        usage,
        provider_metadata,
    } = response;
    let mut events = Vec::new();
    if let Some(reasoning) = reasoning_text {
        events.push(text_event(&model, reasoning, true));
    }
    if !text.is_empty() {
        events.push(text_event(&model, text, false));
    }
    for CompletionToolCall::Function {
        id,
        name,
        arguments_json,
    } in tool_calls
    {
        events.push(CompletionStreamEvent::ToolCallSnapshot {
            provider_id: provider_id.clone(),
            model: model.clone(),
            stream_key: format!("id:{id}"),
            id: Some(id),
            name: Some(name),
            arguments_json,
            authoritative: true,
        });
    }
    events.push(CompletionStreamEvent::Completed {
        provider_id,
        model,
        finish_reason,
        usage,
        provider_metadata,
        end_turn: None,
    });
    events.into_iter()
}
