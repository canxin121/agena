//! SSE and NDJSON framing for provider responses.

use std::{pin::Pin, sync::Arc, time::Duration};

use async_stream::try_stream;
use futures_core::Stream;
use futures_util::StreamExt;
use serde::de::{DeserializeOwned, IgnoredAny};
use serde_json::Value;

#[derive(Debug, thiserror::Error)]
/// Error reading a provider JSON stream.
pub enum ProviderJsonStreamError {
    /// Underlying HTTP body stream failed.
    #[error("HTTP stream error: {0}")]
    Http(#[source] reqwest::Error),
    /// A framed SSE or NDJSON payload could not be parsed as valid JSON.
    #[error("invalid {format} payload")]
    InvalidJson {
        format: &'static str,
        #[source]
        source: serde_json::Error,
    },
    /// A payload failed strict UTF-8 validation.
    #[error("invalid UTF-8 in {format} payload")]
    InvalidUtf8 { format: &'static str },
    /// A single line or SSE frame exceeded the maximum byte limit.
    #[error("provider stream frame exceeds the {limit}-byte limit")]
    FrameLimit { limit: usize },
    /// Retained stream state exceeded the configured byte or item budget.
    #[error("provider stream accumulator exceeds its {max_bytes}-byte or {max_items}-item limit")]
    AccumulatorLimit { max_bytes: usize, max_items: usize },
    /// Background blocking decoder worker panicked or was cancelled.
    #[error("provider stream decoder worker failed: {0}")]
    Worker(#[from] tokio::task::JoinError),
}

impl From<reqwest::Error> for ProviderJsonStreamError {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(crate::sanitize_reqwest_error(error))
    }
}

/// Cumulative limits for data retained by a stream decoder or accumulator.
#[derive(Debug)]
pub struct StreamAccumulatorBudget {
    bytes: usize,
    items: usize,
    max_bytes: usize,
    max_items: usize,
}

impl StreamAccumulatorBudget {
    /// Creates a new accumulator budget with the given byte and item ceilings.
    pub const fn new(max_bytes: usize, max_items: usize) -> Self {
        Self {
            bytes: 0,
            items: 0,
            max_bytes,
            max_items,
        }
    }

    /// Charges `bytes` and `items` against the budget, failing with `AccumulatorLimit` on overflow.
    pub fn charge(&mut self, bytes: usize, items: usize) -> Result<(), ProviderJsonStreamError> {
        let next_bytes = self
            .bytes
            .checked_add(bytes)
            .filter(|total| *total <= self.max_bytes);
        let next_items = self
            .items
            .checked_add(items)
            .filter(|total| *total <= self.max_items);
        match (next_bytes, next_items) {
            (Some(bytes), Some(items)) => {
                self.bytes = bytes;
                self.items = items;
                Ok(())
            }
            _ => Err(ProviderJsonStreamError::AccumulatorLimit {
                max_bytes: self.max_bytes,
                max_items: self.max_items,
            }),
        }
    }
}

/// Decoded payload of a JSON SSE frame.
#[derive(Debug, PartialEq)]
pub enum JsonEventPayload<T = Value> {
    /// A parsed JSON event object.
    Event(T),
    /// The terminal `[DONE]` sentinel frame.
    Done,
}

/// A framed SSE message. Data lines are joined with newlines, and connection
/// control fields on the message are preserved through typed decoding.
#[derive(Debug, PartialEq, Eq)]
pub struct SseEnvelope<T> {
    /// Optional `event:` field name.
    pub event: Option<String>,
    /// Optional `id:` field value.
    pub id: Option<String>,
    /// Optional `retry:` reconnection delay.
    pub retry: Option<Duration>,
    /// Joined or decoded `data:` payload.
    pub data: T,
}

type RawFrame = SseEnvelope<Vec<u8>>;
type ProviderStream<T> = Pin<Box<dyn Stream<Item = Result<T, ProviderJsonStreamError>> + Send>>;

const MAX_FRAME_BYTES: usize = 64 * 1024 * 1024;
const INLINE_DECODE_BYTES: usize = 64 * 1024;
static STREAM_DECODERS: agena_async::BlockingPool = agena_async::BlockingPool::new(2);

/// Framing strategy for Server-Sent Events streams.
#[derive(Clone, Copy)]
pub enum SseFraming {
    /// Standard SSE framing delimited by blank lines.
    Standard,
    /// Accept adjacent complete JSON events without a blank line between them.
    ImplicitJsonBoundaries,
}

#[derive(Clone, Copy)]
enum Framing {
    Sse(SseFraming),
    Ndjson,
}

struct FrameDecoder {
    buffer: Vec<u8>,
    scan_offset: usize,
    skip_lf: bool,
    first_line: bool,
    data: Vec<u8>,
    data_lines: usize,
    event: Option<String>,
    id: Option<String>,
    retry: Option<Duration>,
    framing: Framing,
    done: bool,
}

impl FrameDecoder {
    fn new(framing: Framing) -> Self {
        Self {
            buffer: Vec::new(),
            scan_offset: 0,
            skip_lf: false,
            first_line: true,
            data: Vec::new(),
            data_lines: 0,
            event: None,
            id: None,
            retry: None,
            framing,
            done: false,
        }
    }

    fn flush(&mut self) -> Option<RawFrame> {
        let event = self.event.take();
        let id = self.id.take();
        let retry = self.retry.take();
        if self.data_lines == 0 && event.is_none() && id.is_none() && retry.is_none() {
            return None;
        }
        self.data_lines = 0;
        let data = std::mem::take(&mut self.data);
        self.done = data.trim_ascii() == b"[DONE]";
        Some(SseEnvelope {
            event,
            id,
            retry,
            data,
        })
    }

    fn line(&mut self, mut line: &[u8]) -> Result<Option<RawFrame>, ProviderJsonStreamError> {
        if line.len() > MAX_FRAME_BYTES {
            return Err(ProviderJsonStreamError::FrameLimit {
                limit: MAX_FRAME_BYTES,
            });
        }
        if std::mem::take(&mut self.first_line) {
            line = line.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(line);
        }
        let Framing::Sse(framing) = self.framing else {
            let line = line.trim_ascii();
            return Ok((!line.is_empty()).then(|| SseEnvelope {
                event: None,
                id: None,
                retry: None,
                data: line.to_vec(),
            }));
        };
        if line.is_empty() {
            return Ok(self.flush());
        }
        let (field, value) = line
            .iter()
            .position(|byte| *byte == b':')
            .map(|at| (&line[..at], &line[at + 1..]))
            .unwrap_or((line, b""));
        let value = value.strip_prefix(b" ").unwrap_or(value);
        match field {
            b"data" => {
                // Some compatible endpoints omit blank delimiters between
                // complete JSON messages.
                let flushed = (matches!(framing, SseFraming::ImplicitJsonBoundaries)
                    && self.data_lines == 1
                    && matches!(value.trim_ascii_start().first(), Some(b'{' | b'['))
                    && (self.data.trim_ascii() == b"[DONE]"
                        || serde_json::from_slice::<IgnoredAny>(&self.data).is_ok()))
                .then(|| self.flush())
                .flatten();
                if self.done {
                    return Ok(flushed);
                }
                let separator = usize::from(self.data_lines > 0);
                if self
                    .data
                    .len()
                    .saturating_add(separator)
                    .saturating_add(value.len())
                    > MAX_FRAME_BYTES
                {
                    return Err(ProviderJsonStreamError::FrameLimit {
                        limit: MAX_FRAME_BYTES,
                    });
                }
                if separator != 0 {
                    self.data.push(b'\n');
                }
                self.data.extend_from_slice(value);
                self.data_lines += 1;
                return Ok(flushed);
            }
            b"event" => self.event = Some(String::from_utf8_lossy(value).into_owned()),
            b"id" if !value.contains(&0) => {
                self.id = Some(String::from_utf8_lossy(value).into_owned())
            }
            b"retry" if !value.is_empty() && value.iter().all(u8::is_ascii_digit) => {
                if let Some(delay) = std::str::from_utf8(value)
                    .ok()
                    .and_then(|value| value.parse::<u64>().ok())
                    .map(Duration::from_millis)
                {
                    self.retry = Some(delay);
                }
            }
            _ => {}
        }
        Ok(None)
    }

    fn feed<T>(
        &mut self,
        chunk: &[u8],
        eof: bool,
        decode: impl Fn(RawFrame) -> Result<Option<T>, ProviderJsonStreamError>,
    ) -> Vec<Result<T, ProviderJsonStreamError>> {
        let mut output = Vec::new();
        let mut emit = |frame| -> Result<(), ProviderJsonStreamError> {
            if let Some(frame) = frame
                && let Some(value) = decode(frame)?
            {
                output.push(Ok(value));
            }
            Ok(())
        };
        let result = (|| {
            let mut buffer = std::mem::take(&mut self.buffer);
            buffer.extend_from_slice(chunk);
            let mut consumed = 0;
            for (at, &byte) in buffer.iter().enumerate().skip(self.scan_offset) {
                if std::mem::take(&mut self.skip_lf) && byte == b'\n' {
                    consumed = at + 1;
                    continue;
                }
                if !matches!(byte, b'\r' | b'\n') {
                    continue;
                }
                self.skip_lf = byte == b'\r';
                emit(self.line(&buffer[consumed..at])?)?;
                consumed = at + 1;
                if self.done {
                    return Ok(());
                }
            }
            let tail = &buffer[consumed..];
            if tail.len() > MAX_FRAME_BYTES {
                return Err(ProviderJsonStreamError::FrameLimit {
                    limit: MAX_FRAME_BYTES,
                });
            }
            if eof {
                if !tail.is_empty() {
                    emit(self.line(tail)?)?;
                }
                if !self.done && matches!(self.framing, Framing::Sse(_)) {
                    emit(self.flush())?;
                }
                self.done = true;
            } else {
                self.scan_offset = tail.len();
                buffer.drain(..consumed);
                self.buffer = buffer;
            }
            Ok(())
        })();
        if let Err(error) = result {
            self.done = true;
            output.push(Err(error));
        }
        output
    }
}

fn framed_stream<T: Send + 'static>(
    response: reqwest::Response,
    framing: Framing,
    decode: impl Fn(RawFrame) -> Result<Option<T>, ProviderJsonStreamError> + Send + Sync + 'static,
) -> ProviderStream<T> {
    let decode = Arc::new(decode);
    let activity = crate::provider::registry::stream_watchdog::current_stream_activity();
    Box::pin(try_stream! {
        let mut decoder = FrameDecoder::new(framing);
        let mut stream = response.bytes_stream();
        loop {
            let (chunk, eof) = match stream.next().await {
                Some(chunk) => {
                    let chunk = chunk.map_err(ProviderJsonStreamError::from)?;
                    if !chunk.is_empty() {
                        if let Some(activity) = activity.as_ref() {
                            activity.record();
                        } else {
                            crate::record_stream_activity();
                        }
                    }
                    (chunk, false)
                }
                None => (bytes::Bytes::new(), true),
            };
            tokio::task::consume_budget().await;
            // Charge only bytes being processed this time. Previously
            // scanned fragments remain in the decoder without another scan.
            let events = if chunk.len().saturating_add(decoder.data.len())
                .saturating_add(decoder.buffer.len()) < INLINE_DECODE_BYTES
            {
                decoder.feed(&chunk, eof, &*decode)
            } else {
                let decode = decode.clone();
                let (next, events) = STREAM_DECODERS.run(move || {
                    let events = decoder.feed(&chunk, eof, &*decode);
                    (decoder, events)
                }).await?;
                decoder = next;
                events
            };
            for event in events {
                tokio::task::consume_budget().await;
                yield event?;
            }
            if decoder.done {
                break;
            }
        }
    })
}

/// Read SSE fields and joined data verbatim, including empty data fields.
pub fn sse_frames(response: reqwest::Response) -> ProviderStream<SseEnvelope<Vec<u8>>> {
    framed_stream(response, Framing::Sse(SseFraming::Standard), |frame| {
        Ok(Some(frame))
    })
}

/// Optional context for TRACE logs produced by typed stream decoders.
#[derive(Clone, Debug)]
pub struct StreamTrace {
    /// Provider identifier for log attribution.
    pub provider_id: String,
    /// Adapter protocol kind for log attribution.
    pub adapter_kind: String,
    /// Operation name (for example, `complete_stream`).
    pub operation: String,
}

/// UTF-8 validation mode applied when decoding NDJSON lines.
#[derive(Clone, Copy, Debug, Default)]
pub enum NdjsonUtf8 {
    /// Replace invalid UTF-8 sequences with the Unicode replacement character.
    #[default]
    Lossy,
    /// Reject any line containing invalid UTF-8 bytes.
    Strict,
}

fn typed_json<T>(
    data: &[u8],
    format: &'static str,
    utf8: Option<NdjsonUtf8>,
    trace: Option<&StreamTrace>,
    deserialize: impl FnOnce(&[u8]) -> Result<T, serde_json::Error>,
) -> Result<T, ProviderJsonStreamError> {
    let data = match utf8 {
        Some(NdjsonUtf8::Strict) => {
            std::str::from_utf8(data)
                .map_err(|_| ProviderJsonStreamError::InvalidUtf8 { format })?;
            std::borrow::Cow::Borrowed(data)
        }
        Some(NdjsonUtf8::Lossy) => match String::from_utf8_lossy(data) {
            std::borrow::Cow::Borrowed(text) => std::borrow::Cow::Borrowed(text.as_bytes()),
            std::borrow::Cow::Owned(text) => std::borrow::Cow::Owned(text.into_bytes()),
        },
        None => std::borrow::Cow::Borrowed(data),
    };
    if let Some(trace) = trace
        && tracing::enabled!(target: crate::provider::utils::ADAPTER_LOG_TARGET, tracing::Level::TRACE)
        && let Ok(value) = serde_json::from_slice::<Value>(&data)
    {
        crate::provider::utils::adapter_log_stream_event(
            &trace.provider_id,
            &trace.adapter_kind,
            &trace.operation,
            &value,
        );
    }
    deserialize(&data).map_err(|source| ProviderJsonStreamError::InvalidJson { format, source })
}

fn decode_sse<T>(
    frame: RawFrame,
    utf8: Option<NdjsonUtf8>,
    trace: Option<&StreamTrace>,
    deserialize: impl FnOnce(Option<&str>, &[u8]) -> Result<T, serde_json::Error>,
) -> Result<Option<SseEnvelope<JsonEventPayload<T>>>, ProviderJsonStreamError> {
    let data = frame.data.trim_ascii();
    let data = if data == b"[DONE]" {
        JsonEventPayload::Done
    } else if data.is_empty() {
        return Ok(None);
    } else {
        JsonEventPayload::Event(typed_json(data, "SSE JSON", utf8, trace, |data| {
            deserialize(frame.event.as_deref(), data)
        })?)
    };
    Ok(Some(SseEnvelope {
        event: frame.event,
        id: frame.id,
        retry: frame.retry,
        data,
    }))
}

/// Decode SSE JSON without an intermediate Value, while retaining the event
/// envelope. Use `sse_frames` for non-JSON SSE or control-only frames.
pub fn typed_json_events<T: DeserializeOwned + Send + 'static>(
    response: reqwest::Response,
    trace: Option<StreamTrace>,
) -> ProviderStream<SseEnvelope<JsonEventPayload<T>>> {
    typed_json_events_with(response, trace, SseFraming::Standard, |_, data| {
        serde_json::from_slice(data)
    })
}

/// Decode SSE JSON with the selected framing and access to the event name
/// before choosing how to deserialize the data.
pub fn typed_json_events_with<T: Send + 'static>(
    response: reqwest::Response,
    trace: Option<StreamTrace>,
    framing: SseFraming,
    deserialize: impl Fn(Option<&str>, &[u8]) -> Result<T, serde_json::Error> + Send + Sync + 'static,
) -> ProviderStream<SseEnvelope<JsonEventPayload<T>>> {
    framed_stream(response, Framing::Sse(framing), move |frame| {
        decode_sse(frame, None, trace.as_ref(), &deserialize)
    })
}

/// Streams untyped JSON SSE events along with the terminal `JsonEventPayload::Done` marker.
pub fn json_events_with_done(response: reqwest::Response) -> ProviderStream<JsonEventPayload> {
    framed_stream(
        response,
        Framing::Sse(SseFraming::ImplicitJsonBoundaries),
        |frame| {
            Ok(decode_sse(frame, Some(NdjsonUtf8::Lossy), None, |_, data| {
                serde_json::from_slice(data)
            })?
            .map(|frame| frame.data))
        },
    )
}

/// Streams untyped JSON SSE events, stopping when a `[DONE]` sentinel is encountered.
pub fn json_events(response: reqwest::Response) -> ProviderStream<Value> {
    let mut events = json_events_with_done(response);
    Box::pin(try_stream! {
        while let Some(event) = events.next().await {
            match event? {
                JsonEventPayload::Event(value) => yield value,
                JsonEventPayload::Done => break,
            }
        }
    })
}

/// Streams newline-delimited JSON (NDJSON) values deserialized into `T`.
pub fn typed_json_lines<T: DeserializeOwned + Send + 'static>(
    response: reqwest::Response,
    utf8: NdjsonUtf8,
    trace: Option<StreamTrace>,
) -> ProviderStream<T> {
    framed_stream(response, Framing::Ndjson, move |frame| {
        typed_json(
            &frame.data,
            "JSON line",
            Some(utf8),
            trace.as_ref(),
            |data| serde_json::from_slice(data),
        )
        .map(Some)
    })
}

/// Streams newline-delimited JSON (NDJSON) values as untyped `serde_json::Value` items.
pub fn json_lines(response: reqwest::Response) -> ProviderStream<Value> {
    typed_json_lines(response, NdjsonUtf8::Lossy, None)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fragmented_sse_frames_preserve_fields_and_flush_at_eof() {
        let mut decoder = FrameDecoder::new(Framing::Sse(SseFraming::Standard));
        let mut frames = Vec::new();
        for byte in
            b"\xEF\xBB\xBFid: one\r\nevent: update\rretry: 20\rdata: first\r\ndata\n\n\ndata: last"
        {
            frames.extend(decoder.feed(&[*byte], false, |frame| Ok(Some(frame))));
        }
        frames.extend(decoder.feed(b"", true, |frame| Ok(Some(frame))));
        let frames = frames.into_iter().collect::<Result<Vec<_>, _>>().unwrap();
        assert_eq!(frames.len(), 2);
        assert_eq!(frames[0].id.as_deref(), Some("one"));
        assert_eq!(frames[0].event.as_deref(), Some("update"));
        assert_eq!(frames[0].retry, Some(Duration::from_millis(20)));
        assert_eq!(frames[0].data, b"first\n");
        assert_eq!(frames[1].data, b"last");
    }

    #[tokio::test]
    async fn typed_sse_only_splits_implicit_boundaries_in_compatibility_mode() {
        use futures_util::TryStreamExt;

        #[derive(Debug, PartialEq, serde::Deserialize)]
        struct Chunk {
            value: u8,
        }

        let adjacent = "data: {\"value\":1}\r\ndata: {\"value\":2}\r\ndata: [DONE]\r\n\r\n";
        let response = || oauth2::http::Response::new(adjacent).into();
        let frames = typed_json_events_with(
            response(),
            None,
            SseFraming::ImplicitJsonBoundaries,
            |_, data| serde_json::from_slice::<Chunk>(data),
        )
        .map_ok(|frame| frame.data)
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
        assert_eq!(
            frames,
            [
                JsonEventPayload::Event(Chunk { value: 1 }),
                JsonEventPayload::Event(Chunk { value: 2 }),
                JsonEventPayload::Done,
            ]
        );
        let error = typed_json_events::<Chunk>(response(), None)
            .next()
            .await
            .unwrap()
            .unwrap_err();
        assert!(matches!(error, ProviderJsonStreamError::InvalidJson { .. }));

        let multiline = oauth2::http::Response::new(
            "event: update\nid: item-1\ndata: {\ndata: \"value\": 3\ndata: }\n\n",
        )
        .into();
        let frames = typed_json_events::<Chunk>(multiline, None)
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert_eq!(
            frames,
            [SseEnvelope {
                event: Some("update".to_owned()),
                id: Some("item-1".to_owned()),
                retry: None,
                data: JsonEventPayload::Event(Chunk { value: 3 }),
            }]
        );
    }

    #[test]
    fn strict_ndjson_rejects_invalid_utf8_even_in_unused_fields() {
        let bytes = b"{\"unused\":\"\xFF\"}";
        assert!(matches!(
            typed_json::<IgnoredAny>(bytes, "JSON line", Some(NdjsonUtf8::Strict), None, |data| {
                serde_json::from_slice(data)
            }),
            Err(ProviderJsonStreamError::InvalidUtf8 { .. })
        ));
        assert!(
            typed_json::<IgnoredAny>(bytes, "JSON line", Some(NdjsonUtf8::Lossy), None, |data| {
                serde_json::from_slice(data)
            })
            .is_ok()
        );
    }
}
