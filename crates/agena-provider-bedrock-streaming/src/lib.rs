//! AWS Smithy event-stream decoding for Bedrock Invoke and ConverseStream.

use std::{pin::Pin, pin::pin};

use async_stream::try_stream;
use aws_smithy_eventstream::frame::read_message_from;
use aws_smithy_types::event_stream::{HeaderValue, Message as EventStreamMessage};
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};
use bytes::{Buf, Bytes, BytesMut};
use futures_core::Stream;
use futures_util::StreamExt;
use serde_json::Value;

mod converse;
pub use converse::{
    BedrockConverseContentBlockDelta, BedrockConverseContentBlockStart,
    BedrockConverseReasoningDelta, BedrockConverseStreamEvent, BedrockConverseStreamMetadata,
    BedrockConverseTokenUsage,
};

static FRAME_DECODERS: agena_async::BlockingPool = agena_async::BlockingPool::new(2);
const INLINE_BYTES: usize = 64 * 1024;
const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
const PRELUDE_BYTES: usize = 12;
const FRAME_OVERHEAD: usize = PRELUDE_BYTES + 4;

/// Bedrock service failure carried by a legacy Invoke stream.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{event_type}: {message}")]
pub struct BedrockAnthropicStreamServiceError {
    pub event_type: String,
    pub message: String,
    pub retryable: bool,
}

/// Error returned by [`decode_response`].
#[derive(Debug, thiserror::Error)]
pub enum BedrockAnthropicStreamDecodeError {
    #[error("Bedrock service stream error: {0}")]
    Service(BedrockAnthropicStreamServiceError),
    #[error("Bedrock event-stream decoding: {0}")]
    Decode(String),
}

/// Classification shared by modeled exceptions and unmodeled AWS error codes.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum BedrockStreamServiceErrorKind {
    Throttling,
    Validation,
    ModelTimeout,
    ServiceUnavailable,
    InternalServer,
    ModelStream,
    Unknown,
}

impl BedrockStreamServiceErrorKind {
    fn from_code(code: &str) -> Self {
        const CODES: &[(&str, BedrockStreamServiceErrorKind)] = &[
            (
                "throttlingException",
                BedrockStreamServiceErrorKind::Throttling,
            ),
            ("throttling", BedrockStreamServiceErrorKind::Throttling),
            (
                "tooManyRequestsException",
                BedrockStreamServiceErrorKind::Throttling,
            ),
            (
                "validationException",
                BedrockStreamServiceErrorKind::Validation,
            ),
            (
                "modelTimeoutException",
                BedrockStreamServiceErrorKind::ModelTimeout,
            ),
            (
                "serviceUnavailableException",
                BedrockStreamServiceErrorKind::ServiceUnavailable,
            ),
            (
                "serviceUnavailable",
                BedrockStreamServiceErrorKind::ServiceUnavailable,
            ),
            (
                "internalServerException",
                BedrockStreamServiceErrorKind::InternalServer,
            ),
            (
                "internalError",
                BedrockStreamServiceErrorKind::InternalServer,
            ),
            (
                "internalFailure",
                BedrockStreamServiceErrorKind::InternalServer,
            ),
            (
                "modelStreamErrorException",
                BedrockStreamServiceErrorKind::ModelStream,
            ),
        ];
        CODES
            .iter()
            .find_map(|(name, kind)| code.eq_ignore_ascii_case(name).then_some(*kind))
            .unwrap_or(Self::Unknown)
    }

    fn retryable(self, original_status: Option<u16>) -> bool {
        match self {
            Self::Throttling
            | Self::ModelTimeout
            | Self::ServiceUnavailable
            | Self::InternalServer => true,
            Self::Validation => false,
            Self::ModelStream | Self::Unknown => match original_status {
                Some(408 | 429 | 500..=599) => true,
                Some(400..=499) => false,
                _ => self == Self::ModelStream,
            },
        }
    }
}

/// An AWS service error and any details from the upstream model response.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{event_type}: {message}")]
pub struct BedrockStreamServiceError {
    /// Original wire name from `:exception-type`, `:error-code` or `:event-type`.
    pub event_type: String,
    pub kind: BedrockStreamServiceErrorKind,
    pub message: String,
    pub original_status_code: Option<u16>,
    pub original_message: Option<String>,
    pub retryable: bool,
}

/// Failure reading or decoding an AWS event stream.
#[derive(Debug, thiserror::Error)]
pub enum BedrockStreamDecodeError {
    #[error("Bedrock service stream error: {0}")]
    Service(#[from] BedrockStreamServiceError),
    #[error("Bedrock event-stream transport: {0}")]
    Transport(#[from] reqwest::Error),
    #[error("Bedrock event-stream decoding: {0}")]
    Decode(String),
}

impl BedrockStreamDecodeError {
    /// Whether the failure itself is retryable. The caller owns retry policy.
    pub fn is_retryable(&self) -> bool {
        match self {
            Self::Service(error) => error.retryable,
            Self::Transport(_) => true,
            Self::Decode(_) => false,
        }
    }
}

fn string_header<'a>(message: &'a EventStreamMessage, name: &str) -> Option<&'a str> {
    message
        .headers()
        .iter()
        .find(|header| header.name().as_str().eq_ignore_ascii_case(name))
        .and_then(|header| match header.value() {
            HeaderValue::String(value) => Some(value.as_str()),
            _ => None,
        })
}

fn required_header<'a>(
    message: &'a EventStreamMessage,
    name: &str,
) -> Result<&'a str, BedrockStreamDecodeError> {
    string_header(message, name).ok_or_else(|| {
        BedrockStreamDecodeError::Decode(format!(
            "Bedrock stream frame is missing string {name} header"
        ))
    })
}

fn service_error(
    code: &str,
    kind: BedrockStreamServiceErrorKind,
    header_message: Option<&str>,
    payload: &Value,
) -> BedrockStreamServiceError {
    let field = |name: &str| {
        let fields = payload.as_object()?;
        fields.get(name).or_else(|| {
            fields
                .iter()
                .find_map(|(key, value)| key.eq_ignore_ascii_case(name).then_some(value))
        })
    };
    let original_status_code = field("originalStatusCode").and_then(|value| {
        value
            .as_u64()
            .and_then(|code| u16::try_from(code).ok())
            .or_else(|| value.as_str()?.parse().ok())
    });
    let original_message = field("originalMessage").and_then(Value::as_str);
    let message = header_message
        .or_else(|| {
            field("message")
                .and_then(Value::as_str)
                .filter(|message| !message.trim().is_empty())
        })
        .or_else(|| original_message.filter(|message| !message.trim().is_empty()))
        .unwrap_or(code);
    BedrockStreamServiceError {
        event_type: code.to_owned(),
        kind,
        message: message.to_owned(),
        original_status_code,
        original_message: original_message.map(str::to_owned),
        retryable: kind.retryable(original_status_code),
    }
}

type EventDecoder<T> = fn(&str, &[u8]) -> Result<T, BedrockStreamDecodeError>;

fn decode_message<T>(
    message: &EventStreamMessage,
    decode_event: EventDecoder<T>,
) -> Result<T, BedrockStreamDecodeError> {
    let message_type = required_header(message, ":message-type")?;
    let payload = message.payload();
    if message_type.eq_ignore_ascii_case("error") {
        let code = string_header(message, ":error-code").unwrap_or("unknown");
        let header_message = string_header(message, ":error-message");
        // Unmodeled errors use headers. Some endpoints also provide JSON details.
        let details = serde_json::from_slice(payload).unwrap_or(Value::Null);
        return Err(service_error(
            code,
            BedrockStreamServiceErrorKind::from_code(code),
            header_message,
            &details,
        )
        .into());
    }
    let is_exception = message_type.eq_ignore_ascii_case("exception");
    let event_type = if is_exception {
        required_header(message, ":exception-type")?
    } else if message_type.eq_ignore_ascii_case("event") {
        required_header(message, ":event-type")?
    } else {
        return Err(BedrockStreamDecodeError::Decode(format!(
            "Bedrock stream returned unknown :message-type {message_type:?}"
        )));
    };
    let kind = BedrockStreamServiceErrorKind::from_code(event_type);
    if is_exception || kind != BedrockStreamServiceErrorKind::Unknown {
        let details = if payload.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(payload).map_err(invalid_json)?
        };
        return Err(service_error(event_type, kind, None, &details).into());
    }
    decode_event(event_type, payload)
}

fn invalid_json(error: serde_json::Error) -> BedrockStreamDecodeError {
    BedrockStreamDecodeError::Decode(format!(
        "Bedrock stream payload was not valid JSON: {error}"
    ))
}

fn decode_anthropic_event(
    event_type: &str,
    payload: &[u8],
) -> Result<Value, BedrockStreamDecodeError> {
    if event_type != "chunk" {
        return Err(BedrockStreamDecodeError::Decode(format!(
            "Bedrock Invoke stream returned unknown event type {event_type:?}"
        )));
    }
    let payload: Value = if payload.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(payload).map_err(invalid_json)?
    };
    let encoded = payload
        .get("bytes")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            BedrockStreamDecodeError::Decode(
                "Bedrock chunk event is missing base64 `bytes` field".to_owned(),
            )
        })?;
    let decoded = BASE64_STANDARD.decode(encoded).map_err(|error| {
        BedrockStreamDecodeError::Decode(format!(
            "Bedrock chunk event contained invalid base64: {error}"
        ))
    })?;
    serde_json::from_slice(&decoded).map_err(|error| {
        BedrockStreamDecodeError::Decode(format!(
            "Bedrock chunk contained invalid Anthropic JSON: {error}"
        ))
    })
}

#[derive(Default)]
struct FrameBuffer {
    pending: BytesMut,
    frame_len: Option<usize>,
}

impl FrameBuffer {
    fn push(&mut self, chunk: Bytes) -> Result<(), BedrockStreamDecodeError> {
        if chunk.len() > MAX_FRAME_BYTES
            || self.pending.len().saturating_add(chunk.len()) > 2 * MAX_FRAME_BYTES
        {
            return Err(BedrockStreamDecodeError::Decode(
                "Bedrock event-stream buffer exceeds its size limit".to_owned(),
            ));
        }
        self.pending.extend_from_slice(&chunk);
        Ok(())
    }

    fn take_frame(&mut self) -> Result<Option<Bytes>, BedrockStreamDecodeError> {
        let frame_len = match self.frame_len {
            Some(frame_len) => frame_len,
            None if self.pending.len() < PRELUDE_BYTES => return Ok(None),
            None => {
                let mut prelude = &self.pending[..PRELUDE_BYTES];
                let frame_len = prelude.get_u32() as usize;
                let headers_len = prelude.get_u32() as usize;
                let expected_crc = prelude.get_u32();
                if prelude_crc32(&self.pending[..8]) != expected_crc {
                    return Err(BedrockStreamDecodeError::Decode(
                        "Bedrock event-stream prelude CRC32 mismatch".to_owned(),
                    ));
                }
                if !(FRAME_OVERHEAD..=MAX_FRAME_BYTES).contains(&frame_len)
                    || headers_len == 1
                    || headers_len > frame_len - FRAME_OVERHEAD
                {
                    return Err(BedrockStreamDecodeError::Decode(
                        "Bedrock event-stream frame has an invalid or oversized length".to_owned(),
                    ));
                }
                self.frame_len = Some(frame_len);
                frame_len
            }
        };
        if self.pending.len() < frame_len {
            return Ok(None);
        }
        self.frame_len = None;
        Ok(Some(self.pending.split_to(frame_len).freeze()))
    }
}

// Reflected IEEE CRC32 over the eight length bytes. Smithy checks the full
// message, but its prelude check requires the entire advertised frame first.
fn prelude_crc32(bytes: &[u8]) -> u32 {
    let mut crc = !0_u32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb8_8320 & 0_u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

fn decode_chunks<T: Send + 'static>(
    chunks: impl Stream<Item = Result<Bytes, reqwest::Error>> + Send,
    decode_event: EventDecoder<T>,
) -> impl Stream<Item = Result<T, BedrockStreamDecodeError>> + Send {
    try_stream! {
        let mut chunks = pin!(chunks);
        let mut buffer = FrameBuffer::default();
        while let Some(chunk) = chunks.next().await {
            buffer.push(chunk?)?;
            while let Some(frame) = buffer.take_frame()? {
                tokio::task::consume_budget().await;
                let offload = frame.len() >= INLINE_BYTES;
                let decode = move || {
                    let message = read_message_from(frame)
                        .map_err(|error| BedrockStreamDecodeError::Decode(error.to_string()))?;
                    decode_message(&message, decode_event)
                };
                let event = if offload {
                    FRAME_DECODERS.run(decode).await.map_err(|error| {
                        BedrockStreamDecodeError::Decode(format!("Bedrock frame worker failed: {error}"))
                    })?
                } else {
                    decode()
                };
                yield event?;
            }
        }
        if !buffer.pending.is_empty() {
            Err(BedrockStreamDecodeError::Decode("unexpected end of Bedrock event stream".to_owned()))?;
        }
    }
}

/// Decode an Invoke response with structured service and transport errors.
pub fn decode_bedrock_anthropic_event_stream(
    response: reqwest::Response,
) -> Pin<Box<dyn Stream<Item = Result<Value, BedrockStreamDecodeError>> + Send>> {
    Box::pin(decode_chunks(
        response.bytes_stream(),
        decode_anthropic_event,
    ))
}

/// Decode an Invoke response using the legacy error shape. See
/// [`decode_bedrock_anthropic_event_stream`] for structured error details.
pub fn decode_response(
    response: reqwest::Response,
) -> Pin<Box<dyn Stream<Item = Result<Value, BedrockAnthropicStreamDecodeError>> + Send>> {
    Box::pin(
        decode_bedrock_anthropic_event_stream(response).map(|event| {
            event.map_err(|error| match error {
                BedrockStreamDecodeError::Service(error) => {
                    BedrockAnthropicStreamDecodeError::Service(BedrockAnthropicStreamServiceError {
                        event_type: error.event_type,
                        message: error.message,
                        retryable: error.retryable,
                    })
                }
                BedrockStreamDecodeError::Decode(error) => {
                    BedrockAnthropicStreamDecodeError::Decode(error)
                }
                BedrockStreamDecodeError::Transport(error) => {
                    BedrockAnthropicStreamDecodeError::Decode(error.to_string())
                }
            })
        }),
    )
}

/// Decode a ConverseStream response. A service failure is the final
/// [`BedrockConverseStreamEvent::ServiceError`] item. Transport and framing
/// failures are returned as errors.
pub fn decode_bedrock_converse_event_stream(
    response: reqwest::Response,
) -> Pin<Box<dyn Stream<Item = Result<BedrockConverseStreamEvent, BedrockStreamDecodeError>> + Send>>
{
    Box::pin(
        decode_chunks(response.bytes_stream(), converse::decode_event).map(|event| match event {
            Err(BedrockStreamDecodeError::Service(error)) => {
                Ok(BedrockConverseStreamEvent::ServiceError(error))
            }
            event => event,
        }),
    )
}

#[cfg(test)]
mod tests;
