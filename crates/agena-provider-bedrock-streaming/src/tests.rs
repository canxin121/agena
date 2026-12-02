use std::{error::Error, task::Poll, time::Duration};

use aws_smithy_eventstream::frame::write_message_to;
use aws_smithy_types::event_stream::Header;
use futures_util::{TryStreamExt, stream};
use serde_json::json;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

use super::*;

fn message(headers: &[(&'static str, &str)], payload: Value) -> EventStreamMessage {
    headers.iter().fold(
        EventStreamMessage::new(serde_json::to_vec(&payload).unwrap()),
        |message, (name, value)| {
            message.add_header(Header::new(
                *name,
                HeaderValue::String(value.to_string().into()),
            ))
        },
    )
}

fn frame(message: &EventStreamMessage) -> Bytes {
    let mut bytes = Vec::new();
    write_message_to(message, &mut bytes).unwrap();
    Bytes::from(bytes)
}

fn event_frame(name: &str, payload: Value) -> Bytes {
    frame(&message(
        &[(":message-type", "event"), (":event-type", name)],
        payload,
    ))
}

fn invoke_chunk(event: &Value) -> Bytes {
    let encoded = BASE64_STANDARD.encode(serde_json::to_vec(event).unwrap());
    event_frame("chunk", json!({"bytes": encoded}))
}

#[tokio::test]
async fn corrupt_prelude_is_rejected_when_its_twelfth_byte_arrives() {
    let mut bytes = invoke_chunk(&json!({"type": "message_stop"})).to_vec();
    bytes[..4].copy_from_slice(&(MAX_FRAME_BYTES as u32).to_be_bytes());
    let prelude = Bytes::copy_from_slice(&bytes[..PRELUDE_BYTES]);
    let mut buffer = FrameBuffer::default();
    buffer.push(prelude.slice(..11)).unwrap();
    assert!(buffer.take_frame().unwrap().is_none());

    let chunks =
        stream::iter([Ok(prelude.slice(..11)), Ok(prelude.slice(11..))]).chain(stream::pending());
    let mut decoded = pin!(decode_chunks(chunks, decode_anthropic_event));
    assert!(matches!(
        futures_util::poll!(decoded.next()),
        Poll::Ready(Some(Err(BedrockStreamDecodeError::Decode(detail))))
            if detail.contains("prelude CRC32")
    ));
}

#[test]
fn large_fragments_are_ready_for_a_worker_only_when_the_frame_is_complete() {
    let bytes = invoke_chunk(&json!({"text": "x".repeat(2 * INLINE_BYTES)}));
    let mut buffer = FrameBuffer::default();
    buffer.push(bytes.slice(..INLINE_BYTES)).unwrap();
    assert!(buffer.take_frame().unwrap().is_none());
    assert_eq!(buffer.frame_len, Some(bytes.len()));
    buffer
        .push(bytes.slice(INLINE_BYTES..bytes.len() - 1))
        .unwrap();
    assert!(buffer.take_frame().unwrap().is_none());
    buffer.push(bytes.slice(bytes.len() - 1..)).unwrap();
    assert_eq!(buffer.take_frame().unwrap().unwrap(), bytes);
    assert!(buffer.pending.is_empty());
    assert_eq!(buffer.frame_len, None);
}

#[tokio::test]
async fn invoke_chunks_decode_across_every_byte_and_validate_the_full_message_crc() {
    let event = json!({"type": "content_block_delta", "index": 0,
        "delta": {"type": "text_delta", "text": "中文"}});
    let bytes = invoke_chunk(&event);
    let chunks = (0..bytes.len()).map(|index| Ok(bytes.slice(index..index + 1)));
    let results: Vec<_> = decode_chunks(stream::iter(chunks), decode_anthropic_event)
        .try_collect()
        .await
        .unwrap();
    assert_eq!(results, [event]);
    let mut corrupt = bytes.to_vec();
    *corrupt.last_mut().unwrap() ^= 1;
    let mut decoded = pin!(decode_chunks(
        stream::iter([Ok(corrupt.into())]),
        decode_anthropic_event
    ));
    assert!(matches!(
        decoded.next().await,
        Some(Err(BedrockStreamDecodeError::Decode(detail))) if detail.contains("message checksum")
    ));
    assert!(decoded.next().await.is_none());
}

#[test]
fn message_type_must_be_present_and_string_valued() {
    let missing = message(&[(":event-type", "chunk")], json!({"bytes": "e30="}));
    let non_string = missing
        .clone()
        .add_header(Header::new(":message-type", HeaderValue::Int32(3)));
    let unknown = missing.clone().add_header(Header::new(
        ":message-type",
        HeaderValue::String("unsupported".into()),
    ));
    for input in [missing, non_string, unknown] {
        assert!(matches!(
            decode_message(&input, decode_anthropic_event),
            Err(BedrockStreamDecodeError::Decode(detail)) if detail.contains(":message-type")
        ));
    }
    let malformed_exception = message(
        &[(":message-type", "exception"), (":event-type", "chunk")],
        json!({"bytes": "e30="}),
    );
    assert!(matches!(
        decode_message(&malformed_exception, decode_anthropic_event),
        Err(BedrockStreamDecodeError::Decode(detail)) if detail.contains(":exception-type")
    ));
}

fn invoke_service_error(message: &EventStreamMessage) -> BedrockStreamServiceError {
    match decode_message(message, decode_anthropic_event) {
        Err(BedrockStreamDecodeError::Service(error)) => error,
        other => panic!("expected a service error, got {other:?}"),
    }
}

#[test]
fn modeled_error_codes_are_classified_case_insensitively() {
    use BedrockStreamServiceErrorKind as Kind;
    for (code, kind, retryable) in [
        ("ThrottlingException", Kind::Throttling, true),
        ("VALIDATIONEXCEPTION", Kind::Validation, false),
        ("modelTimeoutException", Kind::ModelTimeout, true),
        (
            "serviceUnavailableException",
            Kind::ServiceUnavailable,
            true,
        ),
        ("internalServerException", Kind::InternalServer, true),
        ("modelStreamErrorException", Kind::ModelStream, true),
        ("futureServiceException", Kind::Unknown, false),
    ] {
        let exception = message(
            &[(":Message-Type", "EXCEPTION"), (":Exception-Type", code)],
            json!({"Message": "specific provider failure"}),
        );
        let error = invoke_service_error(&exception);
        assert_eq!(error.event_type, code);
        assert_eq!(error.kind, kind);
        assert_eq!(error.message, "specific provider failure");
        assert_eq!(error.retryable, retryable);
    }
}

#[test]
fn model_stream_errors_preserve_upstream_status_and_message() {
    for (status, status_code, retryable) in [(json!(403), 403, false), (json!("503"), 503, true)] {
        let exception = message(
            &[
                (":message-type", "exception"),
                (":exception-type", "modelStreamErrorException"),
            ],
            json!({"message": "Bedrock stream closed", "originalMessage": "upstream failed",
                "originalStatusCode": status}),
        );
        let error = invoke_service_error(&exception);
        assert_eq!(error.message, "Bedrock stream closed");
        assert_eq!(error.original_message.as_deref(), Some("upstream failed"));
        assert_eq!(error.original_status_code, Some(status_code));
        assert_eq!(error.retryable, retryable);
    }
}

#[test]
fn unmodeled_errors_classify_codes_and_preserve_the_header_message() {
    let error = message(
        &[
            (":message-type", "error"),
            (":ERROR-CODE", "InTeRnAlErRoR"),
            (":Error-Message", "Service Unavailable"),
        ],
        json!({"message": "fallback"}),
    );
    let error = invoke_service_error(&error);
    assert_eq!(error.event_type, "InTeRnAlErRoR");
    assert_eq!(error.kind, BedrockStreamServiceErrorKind::InternalServer);
    assert_eq!(error.message, "Service Unavailable");
    assert!(error.retryable);

    let unknown = message(
        &[
            (":message-type", "error"),
            (":error-code", "UnmodeledError"),
            (":error-message", ""),
        ],
        json!({"originalMessage": "upstream message", "originalStatusCode": 429}),
    );
    let error = invoke_service_error(&unknown);
    assert_eq!(error.kind, BedrockStreamServiceErrorKind::Unknown);
    assert_eq!(error.message, "");
    assert_eq!(error.original_message.as_deref(), Some("upstream message"));
    assert_eq!(error.original_status_code, Some(429));
    assert!(error.retryable);
}

// Use a real loopback response to test reqwest's body error and the public
// decoding entry points without reading credentials or user configuration.
async fn loopback_response(body: Vec<Bytes>, missing_body_bytes: usize) -> reqwest::Response {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = BufReader::new(socket);
        let mut line = String::new();
        loop {
            let count = socket.read_line(&mut line).await.unwrap();
            assert!(count > 0);
            if line == "\r\n" {
                break;
            }
            line.clear();
        }
        let socket = socket.get_mut();
        let length = body.iter().map(Bytes::len).sum::<usize>() + missing_body_bytes;
        let headers = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.amazon.eventstream\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
        );
        socket.write_all(headers.as_bytes()).await.unwrap();
        for chunk in body {
            socket.write_all(&chunk).await.unwrap();
        }
        socket.shutdown().await.unwrap();
    });
    let response = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(3))
        .build()
        .unwrap()
        .get(format!("http://{address}"))
        .send()
        .await
        .unwrap();
    server.await.unwrap();
    response
}

#[tokio::test]
async fn converse_stream_decodes_the_full_lifecycle() {
    use BedrockConverseContentBlockDelta as Delta;
    use BedrockConverseStreamEvent as Event;

    let frames = [
        ("messageStart", json!({"role": "assistant"})),
        (
            "contentBlockStart",
            json!({"contentBlockIndex": 0, "start": {
            "toolUse": {"toolUseId": "tool-1", "name": "lookup", "type": "function"}}}),
        ),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex": 0, "delta": {
            "toolUse": {"input": "{\"city\":"}}}),
        ),
        ("contentBlockStop", json!({"contentBlockIndex": 0})),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex": 1, "delta": {
            "reasoningContent": {"text": "reasoning"}}}),
        ),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex": 1, "delta": {
            "reasoningContent": {"signature": "opaque-signature"}}}),
        ),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex": 1, "delta": {
            "reasoningContent": {"redactedContent": "AAH/"}}}),
        ),
        ("contentBlockStop", json!({"contentBlockIndex": 1})),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex": 2, "delta": {"text": "你好"}}),
        ),
        ("contentBlockStop", json!({"contentBlockIndex": 2})),
        (
            "messageStop",
            json!({"stopReason": "tool_use",
            "additionalModelResponseFields": {"stop_sequence": null}}),
        ),
        (
            "metadata",
            json!({"usage": {"inputTokens": 4, "outputTokens": 2, "totalTokens": 6,
            "cacheReadInputTokens": 1, "cacheWriteInputTokens": 3, "cacheDetails": [{"ttl": "5m"}]},
            "metrics": {"latencyMs": 17}, "performanceConfig": {"latency": "optimized"},
            "serviceTier": {"type": "default"}, "trace": {"guardrail": {}}}),
        ),
    ];
    let body = frames
        .into_iter()
        .map(|(name, payload)| event_frame(name, payload))
        .collect();
    let response = loopback_response(body, 0).await;
    let events: Vec<_> = decode_bedrock_converse_event_stream(response)
        .try_collect()
        .await
        .unwrap();
    assert_eq!(
        events,
        [
            Event::MessageStart {
                role: "assistant".into()
            },
            Event::ContentBlockStart {
                index: 0,
                start: BedrockConverseContentBlockStart::ToolUse {
                    tool_use_id: "tool-1".into(),
                    name: "lookup".into(),
                    tool_type: Some("function".into()),
                },
            },
            Event::ContentBlockDelta {
                index: 0,
                delta: Delta::ToolUse {
                    input: "{\"city\":".into()
                }
            },
            Event::ContentBlockStop { index: 0 },
            Event::ContentBlockDelta {
                index: 1,
                delta: Delta::ReasoningContent(BedrockConverseReasoningDelta {
                    text: Some("reasoning".into()),
                    signature: None,
                    redacted_content: None,
                }),
            },
            Event::ContentBlockDelta {
                index: 1,
                delta: Delta::ReasoningContent(BedrockConverseReasoningDelta {
                    text: None,
                    signature: Some("opaque-signature".into()),
                    redacted_content: None,
                }),
            },
            Event::ContentBlockDelta {
                index: 1,
                delta: Delta::ReasoningContent(BedrockConverseReasoningDelta {
                    text: None,
                    signature: None,
                    redacted_content: Some(Bytes::from_static(&[0, 1, 255])),
                }),
            },
            Event::ContentBlockStop { index: 1 },
            Event::ContentBlockDelta {
                index: 2,
                delta: Delta::Text("你好".into())
            },
            Event::ContentBlockStop { index: 2 },
            Event::MessageStop {
                stop_reason: "tool_use".into(),
                additional_model_response_fields: Some(json!({"stop_sequence": null})),
            },
            Event::Metadata(Box::new(BedrockConverseStreamMetadata {
                usage: BedrockConverseTokenUsage {
                    input_tokens: 4,
                    output_tokens: 2,
                    total_tokens: 6,
                    cache_read_input_tokens: Some(1),
                    cache_write_input_tokens: Some(3),
                    cache_details: Some(json!([{"ttl": "5m"}])),
                },
                latency_ms: 17,
                trace: Some(json!({"guardrail": {}})),
                performance_config: Some(json!({"latency": "optimized"})),
                service_tier: Some(json!({"type": "default"})),
            })),
        ]
    );
}

#[tokio::test]
async fn converse_service_error_is_a_terminal_event() {
    // Some endpoints report modeled errors as ordinary event frames.
    let frames = vec![
        event_frame("THROTTLINGEXCEPTION", json!({"message": "quota exceeded"})),
        event_frame("messageStart", json!({"role": "assistant"})),
    ];
    let response = loopback_response(frames, 0).await;
    let mut events = decode_bedrock_converse_event_stream(response);
    assert!(matches!(
        events.next().await,
        Some(Ok(BedrockConverseStreamEvent::ServiceError(error)))
            if error.kind == BedrockStreamServiceErrorKind::Throttling
                && error.message == "quota exceeded" && error.retryable
    ));
    assert!(events.next().await.is_none());
}

#[tokio::test]
async fn truncated_http_body_keeps_the_retryable_reqwest_error() {
    let response = loopback_response(vec![invoke_chunk(&json!({"type":"message_start"}))], 1).await;
    let mut stream = decode_bedrock_anthropic_event_stream(response);
    assert_eq!(
        stream.next().await.unwrap().unwrap(),
        json!({"type":"message_start"})
    );
    let error = stream.next().await.unwrap().unwrap_err();
    assert!(matches!(&error, BedrockStreamDecodeError::Transport(_)));
    assert!(error.is_retryable());
    let source = error
        .source()
        .unwrap()
        .downcast_ref::<reqwest::Error>()
        .unwrap();
    assert!(source.source().is_some());
    assert!(stream.next().await.is_none());
}
