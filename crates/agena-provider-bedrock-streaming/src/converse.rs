use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use bytes::Bytes;
use serde_json::{Map, Value};

use crate::{BedrockStreamDecodeError, BedrockStreamServiceError, invalid_json};

/// A decoded event from the Bedrock ConverseStream API.
#[derive(Debug, Clone, PartialEq)]
pub enum BedrockConverseStreamEvent {
    MessageStart {
        role: String,
    },
    ContentBlockStart {
        index: usize,
        start: BedrockConverseContentBlockStart,
    },
    ContentBlockDelta {
        index: usize,
        delta: BedrockConverseContentBlockDelta,
    },
    ContentBlockStop {
        index: usize,
    },
    MessageStop {
        stop_reason: String,
        additional_model_response_fields: Option<Value>,
    },
    Metadata(Box<BedrockConverseStreamMetadata>),
    ServiceError(BedrockStreamServiceError),
}

/// The initial payload of a Converse content block.
#[derive(Debug, Clone, PartialEq)]
pub enum BedrockConverseContentBlockStart {
    ToolUse {
        tool_use_id: String,
        name: String,
        tool_type: Option<String>,
    },
    /// Other block types such as image or tool result.
    Other(Map<String, Value>),
}

/// One increment of content in a Converse content block.
#[derive(Debug, Clone, PartialEq)]
pub enum BedrockConverseContentBlockDelta {
    Text(String),
    ToolUse {
        /// A fragment of the tool input JSON.
        input: String,
    },
    ReasoningContent(BedrockConverseReasoningDelta),
    /// Other delta types such as citation, image or tool result.
    Other(Map<String, Value>),
}

/// Reasoning content and any opaque continuation data returned by the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BedrockConverseReasoningDelta {
    pub text: Option<String>,
    pub signature: Option<String>,
    /// The decoded bytes of the redacted reasoning blob.
    pub redacted_content: Option<Bytes>,
}

/// Usage, latency and optional diagnostic data for a Converse response.
#[derive(Debug, Clone, PartialEq)]
pub struct BedrockConverseStreamMetadata {
    pub usage: BedrockConverseTokenUsage,
    pub latency_ms: u64,
    pub trace: Option<Value>,
    pub performance_config: Option<Value>,
    pub service_tier: Option<Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct BedrockConverseTokenUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cache_read_input_tokens: Option<u64>,
    pub cache_write_input_tokens: Option<u64>,
    pub cache_details: Option<Value>,
}

pub(super) fn decode_event(
    event_type: &str,
    payload: &[u8],
) -> Result<BedrockConverseStreamEvent, BedrockStreamDecodeError> {
    // Deserialize the frame once and move owned fields into the event.
    let mut fields: Map<String, Value> = serde_json::from_slice(payload).map_err(invalid_json)?;
    use BedrockConverseStreamEvent as Event;
    match event_type {
        "messageStart" => Ok(Event::MessageStart {
            role: take_string(&mut fields, "role")?,
        }),
        "contentBlockStart" => Ok(Event::ContentBlockStart {
            index: block_index(&fields)?,
            start: decode_start(take_object(&mut fields, "start")?)?,
        }),
        "contentBlockDelta" => Ok(Event::ContentBlockDelta {
            index: block_index(&fields)?,
            delta: decode_delta(take_object(&mut fields, "delta")?)?,
        }),
        "contentBlockStop" => Ok(Event::ContentBlockStop {
            index: block_index(&fields)?,
        }),
        "messageStop" => Ok(Event::MessageStop {
            stop_reason: take_string(&mut fields, "stopReason")?,
            additional_model_response_fields: fields.remove("additionalModelResponseFields"),
        }),
        "metadata" => decode_metadata(fields).map(|metadata| Event::Metadata(Box::new(metadata))),
        _ => Err(BedrockStreamDecodeError::Decode(format!(
            "Bedrock ConverseStream returned unknown event type {event_type:?}"
        ))),
    }
}

fn decode_start(
    mut start: Map<String, Value>,
) -> Result<BedrockConverseContentBlockStart, BedrockStreamDecodeError> {
    if !start.contains_key("toolUse") {
        return Ok(BedrockConverseContentBlockStart::Other(start));
    }
    let mut tool = take_object(&mut start, "toolUse")?;
    Ok(BedrockConverseContentBlockStart::ToolUse {
        tool_use_id: take_string(&mut tool, "toolUseId")?,
        name: take_string(&mut tool, "name")?,
        tool_type: take_optional_string(&mut tool, "type")?,
    })
}

fn decode_delta(
    mut delta: Map<String, Value>,
) -> Result<BedrockConverseContentBlockDelta, BedrockStreamDecodeError> {
    use BedrockConverseContentBlockDelta as Delta;
    if delta.contains_key("text") {
        return take_string(&mut delta, "text").map(Delta::Text);
    }
    if delta.contains_key("toolUse") {
        let mut tool = take_object(&mut delta, "toolUse")?;
        return Ok(Delta::ToolUse {
            input: take_string(&mut tool, "input")?,
        });
    }
    if delta.contains_key("reasoningContent") {
        let mut reasoning = take_object(&mut delta, "reasoningContent")?;
        let redacted_content = take_optional_string(&mut reasoning, "redactedContent")?
            .map(|encoded| BASE64_STANDARD.decode(encoded).map(Bytes::from))
            .transpose()
            .map_err(|error| {
                BedrockStreamDecodeError::Decode(format!(
                    "Bedrock ConverseStream redactedContent contained invalid base64: {error}"
                ))
            })?;
        return Ok(Delta::ReasoningContent(BedrockConverseReasoningDelta {
            text: take_optional_string(&mut reasoning, "text")?,
            signature: take_optional_string(&mut reasoning, "signature")?,
            redacted_content,
        }));
    }
    Ok(Delta::Other(delta))
}

fn decode_metadata(
    mut fields: Map<String, Value>,
) -> Result<BedrockConverseStreamMetadata, BedrockStreamDecodeError> {
    let mut usage = take_object(&mut fields, "usage")?;
    let metrics = take_object(&mut fields, "metrics")?;
    Ok(BedrockConverseStreamMetadata {
        usage: BedrockConverseTokenUsage {
            input_tokens: required_u64(&usage, "inputTokens")?,
            output_tokens: required_u64(&usage, "outputTokens")?,
            total_tokens: required_u64(&usage, "totalTokens")?,
            cache_read_input_tokens: optional_u64(&usage, "cacheReadInputTokens")?,
            cache_write_input_tokens: optional_u64(&usage, "cacheWriteInputTokens")?,
            cache_details: usage.remove("cacheDetails"),
        },
        latency_ms: required_u64(&metrics, "latencyMs")?,
        trace: fields.remove("trace"),
        performance_config: fields.remove("performanceConfig"),
        service_tier: fields.remove("serviceTier"),
    })
}

fn block_index(fields: &Map<String, Value>) -> Result<usize, BedrockStreamDecodeError> {
    usize::try_from(required_u64(fields, "contentBlockIndex")?)
        .map_err(|_| invalid_field("contentBlockIndex", "a supported block index"))
}

fn take_object(
    fields: &mut Map<String, Value>,
    key: &str,
) -> Result<Map<String, Value>, BedrockStreamDecodeError> {
    match fields.remove(key) {
        Some(Value::Object(object)) => Ok(object),
        _ => Err(invalid_field(key, "an object")),
    }
}

fn take_string(
    fields: &mut Map<String, Value>,
    key: &str,
) -> Result<String, BedrockStreamDecodeError> {
    take_optional_string(fields, key)?.ok_or_else(|| invalid_field(key, "a string"))
}

fn take_optional_string(
    fields: &mut Map<String, Value>,
    key: &str,
) -> Result<Option<String>, BedrockStreamDecodeError> {
    match fields.remove(key) {
        Some(Value::String(string)) => Ok(Some(string)),
        None | Some(Value::Null) => Ok(None),
        _ => Err(invalid_field(key, "a string")),
    }
}

fn required_u64(fields: &Map<String, Value>, key: &str) -> Result<u64, BedrockStreamDecodeError> {
    optional_u64(fields, key)?.ok_or_else(|| invalid_field(key, "a non-negative integer"))
}

fn optional_u64(
    fields: &Map<String, Value>,
    key: &str,
) -> Result<Option<u64>, BedrockStreamDecodeError> {
    match fields.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(number) => number
            .as_u64()
            .map(Some)
            .ok_or_else(|| invalid_field(key, "a non-negative integer")),
    }
}

fn invalid_field(key: &str, expected: &str) -> BedrockStreamDecodeError {
    BedrockStreamDecodeError::Decode(format!(
        "Bedrock ConverseStream field {key:?} must be {expected}"
    ))
}
