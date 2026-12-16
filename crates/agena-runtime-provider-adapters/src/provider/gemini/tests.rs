use super::*;
use serde_json::json;

#[test]
fn gemini_user_agent_is_stable_with_adapter_and_request_overrides() {
    let mut request: CompletionRequest = serde_json::from_value(json!({
        "model": "gemini-request",
        "messages": []
    }))
    .unwrap();
    let build = |extra_headers| {
        GeminiAdapter::new_managed_with_options(
            reqwest::Client::new(),
            crate::test_support::api_key("key"),
            "https://gemini.example.test/v1beta",
            "gemini-default",
            GeminiAdapterOptions {
                extra_headers,
                ..Default::default()
            },
        )
    };
    let standard = build(HashMap::new());
    assert_eq!(
        standard.completion_request_headers(&request)["user-agent"],
        AGENA_USER_AGENT
    );

    let explicit = build(HashMap::from([(
        "User-Agent".into(),
        "adapter-agent/1".into(),
    )]));
    assert_eq!(
        explicit.completion_request_headers(&request)["User-Agent"],
        "adapter-agent/1"
    );

    request
        .request_override
        .headers
        .insert("USER-AGENT".into(), "request-agent/2".into());
    let headers = explicit.completion_request_headers(&request);
    assert_eq!(headers["USER-AGENT"], "request-agent/2");
    assert!(!headers.contains_key("user-agent"));
}

use agena_provider::{CompletionToolCall, ProviderErrorKind};
use futures_util::SinkExt;
use tokio::net::TcpListener;
use tokio_tungstenite::{
    accept_hdr_async,
    tungstenite::{
        Message,
        handshake::server::{Request, Response},
        protocol::{CloseFrame, frame::coding::CloseCode},
    },
};

use super::protocol::spawn_mock_server;

fn adapter(base_url: impl Into<String>, options: GeminiAdapterOptions) -> GeminiAdapter {
    GeminiAdapter::new_managed_with_options(
        reqwest::Client::new(),
        crate::test_support::api_key("managed-key"),
        base_url,
        "gemini-3.8-flash",
        options,
    )
}

fn request(model: &str) -> CompletionRequest {
    serde_json::from_value(json!({
        "model": model,
        "messages": [{"role":"user","parts":[{"type":"text","text":"Hello"}]}]
    }))
    .unwrap()
}

#[tokio::test]
async fn generate_stream_keeps_part_order_tail_usage_and_parallel_replay() {
    let sse_body = concat!(
        "data: {\"candidates\":[{\"index\":3,\"finishReason\":\"\",\"content\":{\"parts\":[",
        "{\"text\":\"Before.\",\"thoughtSignature\":\"signed-before\"},",
        "{\"thought\":true,\"text\":\"Planning.\",\"thoughtSignature\":\"signed-thought\"},",
        "{\"executableCode\":{\"language\":\"PYTHON\",\"code\":\"print(42)\"}},",
        "{\"functionCall\":{\"name\":\"tools_call\",\"args\":{\"tool\":\"first\"}},\"thoughtSignature\":\"signed-call\"},",
        "{\"codeExecutionResult\":{\"outcome\":\"OUTCOME_OK\",\"output\":\"42\"}},",
        "{\"inlineData\":{\"mimeType\":\"image/png\",\"data\":\"YWJj\"}},",
        "{\"functionCall\":{\"name\":\"tools_call\",\"args\":{\"tool\":\"second\"}}},",
        "{\"text\":\"After.\",\"thoughtSignature\":\"signed-after\"}]}}]}\n\n",
        "data: {\"candidates\":[{\"index\":3,\"finishReason\":\"STOP\"}],\"usageMetadata\":{\"promptTokenCount\":17}}\n\n",
        "data: {\"usageMetadata\":{\"candidatesTokenCount\":9}}\n\n",
    );
    let (origin, peer) = spawn_mock_server(
        "HTTP/1.1 200 OK",
        "Content-Type: text/event-stream\r\n",
        sse_body,
    )
    .await;
    let adapter = adapter(
        format!("{origin}/gateway/v1beta/?tenant=workspace/"),
        GeminiAdapterOptions {
            auth_header: Some(("X-Customer".to_owned(), None)),
            ..Default::default()
        },
    );
    let mut request = request("gemini-3.8-flash");
    request
        .request_override
        .headers
        .insert("x-CUSTOMER".into(), "caller-value".into());
    let events = adapter
        .complete_stream(request.clone())
        .await
        .unwrap()
        .collect::<Vec<_>>()
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .unwrap();
    let captured = peer.await.unwrap();
    let target = captured.split_whitespace().nth(1).unwrap();
    let url = url::Url::parse(&format!("{origin}{target}")).unwrap();
    assert_eq!(
        url.path(),
        "/gateway/v1beta/models/gemini-3.8-flash:streamGenerateContent"
    );
    assert_eq!(
        url.query_pairs().into_owned().collect::<Vec<_>>(),
        [
            ("tenant".to_owned(), "workspace/".to_owned()),
            ("alt".to_owned(), "sse".to_owned())
        ]
    );
    assert_eq!(
        captured
            .lines()
            .map(str::to_ascii_lowercase)
            .filter(|line| line.starts_with("x-customer:"))
            .collect::<Vec<_>>(),
        ["x-customer: managed-key"],
    );

    assert!(matches!(events.as_slice(), [
        CompletionStreamEvent::TextDelta { delta: before, .. },
        CompletionStreamEvent::ThinkingDelta { delta: thought, .. },
        CompletionStreamEvent::TextDelta { delta: code, .. },
        CompletionStreamEvent::ToolCallDelta { .. },
        CompletionStreamEvent::TextDelta { delta: result, .. },
        CompletionStreamEvent::TextDelta { delta: media, .. },
        CompletionStreamEvent::ToolCallDelta { .. },
        CompletionStreamEvent::TextDelta { delta: after, .. },
        CompletionStreamEvent::Completed { finish_reason: Some(CompletionFinishReason::ToolCalls), .. },
    ] if before == "Before." && thought == "Planning." && code.contains("print(42)")
        && result.contains("42") && media.contains("data:image/png;base64,YWJj") && after == "After."));
    let response = utils::aggregate_stream(
        PROVIDER_ID,
        request.model.clone(),
        futures_util::stream::iter(events.into_iter().map(Ok)),
    )
    .await
    .unwrap();
    let usage = response.usage.unwrap();
    assert_eq!((usage.input_tokens, usage.output_tokens), (17, 9));
    let [
        CompletionToolCall::Function {
            id: first,
            arguments_json: first_args,
            ..
        },
        CompletionToolCall::Function {
            id: second,
            arguments_json: second_args,
            ..
        },
    ] = response.tool_calls.as_slice()
    else {
        panic!("expected two function calls")
    };
    assert_ne!(first, second);

    request.turns.push(serde_json::from_value(json!({
        "role": "assistant",
        "parts": [
            {"type":"reasoning","text":response.reasoning_text.unwrap()},
            {"type":"text","text":response.text},
            {"type":"tool_call","id":first,"function":"tools_call","arguments_json":first_args},
            {"type":"tool_result","tool_call_id":first,"function":"tools_call","output_json":"{}","attachments":[
                {"kind":"image","mime":"image/png","source":{"type":"base64","data":"YWJj"}}
            ]},
            {"type":"tool_call","id":second,"function":"tools_call","arguments_json":second_args},
            {"type":"tool_result","tool_call_id":second,"function":"tools_call","output_json":"{}","attachments":[
                {"kind":"audio","mime":"audio/wav","source":{"type":"base64","data":"ZGVm"}}
            ]}
        ],
        "provider_state": {"gemini_thought_signatures": response.provider_metadata.unwrap()["gemini_thought_signatures"]}
    })).unwrap());
    let (body, _) = adapter.prepare_generate_request(request).await.unwrap();
    let contents = body["contents"].as_array().unwrap();
    assert_eq!(contents.len(), 4);
    let model_parts = contents[1]["parts"].as_array().unwrap();
    assert_eq!(
        model_parts[0],
        json!({"text":"Before.","thoughtSignature":"signed-before"})
    );
    assert_eq!(
        model_parts[1],
        json!({"text":"Planning.","thought":true,"thoughtSignature":"signed-thought"})
    );
    assert_eq!(model_parts[2]["executableCode"]["code"], "print(42)");
    assert_eq!(model_parts[3]["thoughtSignature"], "signed-call");
    assert_eq!(model_parts[4]["codeExecutionResult"]["output"], "42");
    assert_eq!(model_parts[5]["inlineData"]["data"], "YWJj");
    assert_eq!(model_parts[6]["functionCall"]["id"], *second);
    assert!(model_parts[6].get("thoughtSignature").is_none());
    assert_eq!(
        model_parts[7],
        json!({"text":"After.","thoughtSignature":"signed-after"})
    );
    // Consecutive tool results share one function-response turn, and native
    // Gemini 3 media stays nested inside its function response. Legacy media
    // must not share that turn; it follows in its own user content.
    let results = contents[2]["parts"].as_array().unwrap();
    assert_eq!(results.len(), 2);
    assert_eq!(results[0]["functionResponse"]["id"], *first);
    assert_eq!(
        results[0]["functionResponse"]["parts"][0]["inlineData"]["data"],
        "YWJj"
    );
    assert_eq!(results[1]["functionResponse"]["id"], *second);
    assert!(
        results
            .iter()
            .all(|part| part.get("functionResponse").is_some())
    );
    let media = contents[3]["parts"].as_array().unwrap();
    assert_eq!(contents[3]["role"], "user");
    assert!(media[0]["text"].as_str().unwrap().contains(second));
    assert_eq!(media[1]["inlineData"]["data"], "ZGVm");
    assert!(
        media
            .iter()
            .all(|part| part.get("functionResponse").is_none())
    );
}

#[tokio::test]
async fn generate_separates_system_and_user_updates_from_tool_result_turns() {
    let adapter = adapter("https://gemini.example.test/v1beta", Default::default());
    let request: CompletionRequest = serde_json::from_value(json!({
        "model": "gemini-3.8-flash",
        "messages": [
            {"role":"user","parts":[{"type":"text","text":"Hello"}]},
            {"role":"assistant","parts":[{"type":"tool_call","id":"call_1","function":"tools_call","arguments_json":"{}"}]},
            {"role":"tool","parts":[{"type":"tool_result","tool_call_id":"call_1","function":"tools_call","output_json":"{}"}]},
            {"role":"system","parts":[{"type":"system_message","text":"system update"}]},
            {"role":"user","parts":[{"type":"text","text":"second user message"}]},
            {"role":"assistant","parts":[{"type":"tool_call","id":"call_2","function":"tools_call","arguments_json":"{}"}]},
            {"role":"tool","parts":[{"type":"tool_result","tool_call_id":"call_2","function":"tools_call","output_json":"{}"}]}
        ]
    }))
    .unwrap();
    let (body, _) = adapter.prepare_generate_request(request).await.unwrap();
    let contents = body["contents"].as_array().unwrap();
    let roles = contents
        .iter()
        .map(|content| content["role"].as_str().unwrap())
        .collect::<Vec<_>>();
    assert_eq!(
        roles,
        ["user", "model", "user", "user", "user", "model", "user"]
    );
    assert_eq!(contents[2]["parts"].as_array().unwrap().len(), 1);
    assert!(contents[2]["parts"][0].get("functionResponse").is_some());
    let system_parts = contents[3]["parts"].as_array().unwrap();
    assert!(
        system_parts
            .iter()
            .all(|part| part.get("functionResponse").is_none())
    );
    assert!(
        system_parts[0]["text"]
            .as_str()
            .unwrap()
            .contains("system update")
    );
    assert_eq!(contents[4]["parts"][0]["text"], "second user message");
    assert_eq!(contents[6]["parts"].as_array().unwrap().len(), 1);
    assert!(contents[6]["parts"][0].get("functionResponse").is_some());
}

#[tokio::test]
async fn generate_replay_layout_without_signature_inserts_skip_sentinel() {
    let adapter = adapter("https://gemini.example.test/v1beta", Default::default());
    let request: CompletionRequest = serde_json::from_value(json!({
        "model": "gemini-3.8-flash",
        "messages": [
            {"role":"user","parts":[{"type":"text","text":"Hello"}]},
            {"role":"assistant",
             "parts":[{"type":"tool_call","id":"call_x","function":"tools_call","arguments_json":"{}"}],
             "provider_state":{"gemini_thought_signatures":{
                 "$generate_content_parts":"[{\"kind\":{\"call\":{\"id\":\"call_x\"}},\"span\":{\"bytes\":0}}]"
             }}}
        ]
    }))
    .unwrap();
    let (body, _) = adapter.prepare_generate_request(request).await.unwrap();
    let model_parts = body["contents"][1]["parts"].as_array().unwrap();
    assert_eq!(model_parts.len(), 1);
    assert_eq!(model_parts[0]["functionCall"]["id"], "call_x");
    assert_eq!(
        model_parts[0]["thoughtSignature"],
        agena_provider::GEMINI_SKIP_THOUGHT_SIGNATURE
    );
}

#[test]
fn generate_response_tolerates_explicit_null_optional_fields() {
    let mut projection = GenerateProjection::default();
    let response: GenerateResponse = serde_json::from_value(
        json!({"candidates": null, "usageMetadata": {"promptTokenCount": 5}}),
    )
    .unwrap();
    assert!(
        projection
            .project(response, "gemini-3.8-flash")
            .unwrap()
            .is_empty()
    );
    let response: GenerateResponse = serde_json::from_value(json!({
        "candidates": [{"content": {"role": "model", "parts": null}}],
        "usageMetadata": null
    }))
    .unwrap();
    assert!(
        projection
            .project(response, "gemini-3.8-flash")
            .unwrap()
            .is_empty()
    );
}

#[test]
fn generate_projection_checks_candidate_index_and_returns_rpc_and_finish_details() {
    let mut projection = GenerateProjection::default();
    let parse = |value| serde_json::from_value::<GenerateResponse>(value).unwrap();
    let idless_call = json!({"candidates":[{"index":7,"content":{"parts":[
        {"functionCall":{"name":"tools_call","args":{}}}
    ]}}]});
    let project_call = |projection: &mut GenerateProjection| {
        let mut parts = projection
            .project(parse(idless_call.clone()), "test")
            .unwrap();
        let Some(OutputPart::Call(CompletionToolCall::Function { id, .. })) = parts.pop() else {
            panic!("missing tool call")
        };
        id
    };
    assert_ne!(
        project_call(&mut projection),
        project_call(&mut GenerateProjection::default())
    );
    let Err(error) = projection.project(
        parse(json!({"candidates":[{"index":6,"finishReason":"STOP"}]})),
        "test",
    ) else {
        panic!("the candidate index changed")
    };
    assert_eq!(
        error.provider_error_kind(),
        Some(ProviderErrorKind::MalformedResponse)
    );

    let Err(error) = projection.project(
        parse(json!({
            "error":{"status":"DEADLINE_EXCEEDED","code":504,"message":"Gateway timed out"},
            "candidates":[{"index":1}]
        })),
        "test",
    ) else {
        panic!("the upstream sent an RPC error")
    };
    assert_eq!(
        error.provider_error_kind(),
        Some(ProviderErrorKind::Timeout)
    );
    assert!(error.retryable());

    let Err(error) = projection.project(parse(json!({
        "candidates":[{"index":7,"finishReason":"MALFORMED_FUNCTION_CALL","finishMessage":"function name was missing"}]
    })), "test") else { panic!("the function call was malformed") };
    assert_eq!(
        error.provider_error_kind(),
        Some(ProviderErrorKind::ToolProtocolViolation)
    );
    assert!(error.to_string().contains("function name was missing"));
}

#[tokio::test]
async fn generate_prompt_block_completes_without_a_second_request() {
    let (base_url, peer) = spawn_mock_server(
        "HTTP/1.1 200 OK",
        "Content-Type: application/json\r\n",
        r#"{"promptFeedback":{"blockReason":"SAFETY","blockReasonMessage":"blocked fixture"}}"#,
    )
    .await;
    let response = adapter(base_url, GeminiAdapterOptions::default())
        .complete(request("gemini-3.8-flash"))
        .await
        .unwrap();
    assert!(
        peer.await
            .unwrap()
            .starts_with("POST /models/gemini-3.8-flash:generateContent ")
    );
    assert_eq!(
        response.finish_reason,
        Some(CompletionFinishReason::ContentFilter)
    );
    assert_eq!(
        response.provider_metadata.unwrap()["block_reason_message"],
        "blocked fixture"
    );
}

#[tokio::test]
async fn generate_request_validates_candidate_count_and_file_data_and_serializes_safety() {
    let adapter = adapter(
        "https://example.test/v1beta",
        GeminiAdapterOptions::default(),
    );
    let mut request: CompletionRequest = serde_json::from_value(json!({
        "model":"gemini-3.8-flash",
        "messages":[{"role":"user","parts":[{"type":"attachment","attachment":{
            "kind":"pdf","mime":"application/pdf","source":{"type":"url","url":"gs://example/document.pdf"}
        }}]}],
        "request_override":{"body_patch":{
            "generationConfig":{"candidateCount":2},
            "safetySettings":[{"category":"HARM_CATEGORY_HARASSMENT","threshold":"BLOCK_ONLY_HIGH"}]
        }}
    })).unwrap();
    let Err(error) = adapter.prepare_generate_request(request.clone()).await else {
        panic!("more than one candidate was accepted");
    };
    assert!(matches!(error, ProviderError::Config(_)));
    assert!(error.to_string().contains("candidateCount"));
    request
        .request_override
        .body_patch
        .remove("generationConfig");
    let (body, _) = adapter
        .prepare_generate_request(request.clone())
        .await
        .unwrap();
    assert_eq!(
        body["contents"][0]["parts"][0]["fileData"],
        json!({
            "mimeType":"application/pdf","fileUri":"gs://example/document.pdf"
        })
    );
    assert_eq!(
        body["safetySettings"][0],
        json!({
            "category":"HARM_CATEGORY_HARASSMENT","threshold":"BLOCK_ONLY_HIGH"
        })
    );
    let agena_provider::CompletionInputPart::Attachment { attachment } =
        &mut request.turns[0].parts[0]
    else {
        panic!("expected attachment")
    };
    attachment.source = agena_provider::CompletionInputAttachmentSource::Url {
        url: "file:///etc/passwd".to_owned(),
    };
    let Err(error) = adapter.prepare_generate_request(request).await else {
        panic!("an unsupported file URI was accepted");
    };
    assert!(matches!(error, ProviderError::Config(_)));
    assert!(error.to_string().contains("fileData"));
}

// The upstream WebSocket accept callback fixes the error type.
#[allow(clippy::result_large_err)]
#[tokio::test]
async fn live_waits_for_turn_complete_and_preserves_close_details() {
    for complete in [true, false] {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let peer = tokio::spawn(async move {
            let (socket, _) = listener.accept().await.unwrap();
            let mut socket = accept_hdr_async(socket, |request: &Request, response: Response| {
                assert_eq!(request.headers().get_all("x-customer").iter().count(), 1);
                assert_eq!(request.headers()["x-customer"], "managed-key");
                Ok(response)
            })
            .await
            .unwrap();
            let setup = socket.next().await.unwrap().unwrap().into_text().unwrap();
            let setup: Value = serde_json::from_str(&setup).unwrap();
            assert!(
                setup["setup"]["generationConfig"]
                    .get("thinkingConfig")
                    .is_none()
            );
            socket
                .send(Message::Text(r#"{"setupComplete":{}}"#.into()))
                .await
                .unwrap();
            socket.next().await.unwrap().unwrap();
            socket
                .send(Message::Text(
                    r#"{"serverContent":{"modelTurn":{"parts":[{"text":"partial text"}]}}}"#.into(),
                ))
                .await
                .unwrap();
            let terminal = if complete {
                Message::Text(r#"{"serverContent":{"turnComplete":true},"usageMetadata":{"responseTokenCount":7}}"#.into())
            } else {
                Message::Close(Some(CloseFrame {
                    code: CloseCode::Away,
                    reason: "fixture closed early".into(),
                }))
            };
            socket.send(terminal).await.unwrap();
        });
        let adapter = adapter(
            format!("http://{address}/v1beta"),
            GeminiAdapterOptions {
                auth_header: Some(("X-Customer".to_owned(), None)),
                stream_mode: GeminiStreamMode::RealtimeWebSocket,
                ..Default::default()
            },
        );
        let mut request = request("gemini-3.8-live");
        request.thinking = Some(ThinkingRequest::Effort {
            effort: ReasoningEffort::High,
        });
        request
            .request_override
            .headers
            .insert("X-CUSTOMER".to_owned(), "caller-value".to_owned());
        let mut stream = adapter.complete_stream(request).await.unwrap();
        assert!(
            matches!(stream.next().await.unwrap().unwrap(), CompletionStreamEvent::TextDelta { delta, .. } if delta == "partial text")
        );
        let outcome = stream.next().await.unwrap();
        if complete {
            assert!(
                matches!(outcome.unwrap(), CompletionStreamEvent::Completed {
                finish_reason: Some(CompletionFinishReason::Stop), usage: Some(usage), ..
            } if usage.output_tokens == 7)
            );
        } else {
            let error = outcome.unwrap_err();
            assert_eq!(
                error.provider_error_kind(),
                Some(ProviderErrorKind::MalformedResponse)
            );
            assert!(error.to_string().contains("code=1001"));
            assert!(error.to_string().contains("fixture closed early"));
        }
        peer.await.unwrap();
    }
}

#[tokio::test]
async fn live_rejects_blocking_tools_and_classifies_upgrade_unauthorized() {
    let options = GeminiAdapterOptions {
        stream_mode: GeminiStreamMode::RealtimeWebSocket,
        ..Default::default()
    };
    let mut with_tools = request("gemini-3.8-live");
    with_tools
        .tool_api_functions
        .push(agena_provider::ToolApiDefinition {
            name: "tools_call".to_owned(),
            description: String::new(),
            input_schema: json!({}),
            output_schema: json!({}),
        });
    let result = adapter("http://127.0.0.1:1/v1beta", options.clone())
        .complete_stream(with_tools)
        .await;
    assert!(
        matches!(result, Err(ProviderError::Config(message)) if message.contains("same-session toolResponse"))
    );

    let (base_url, peer) = spawn_mock_server(
        "HTTP/1.1 401 Unauthorized",
        "Content-Type: application/json\r\n",
        r#"{"error":{"code":401,"status":"UNAUTHENTICATED","message":"fixture denied"}}"#,
    )
    .await;
    let error = adapter(format!("{base_url}/v1beta"), options)
        .complete(request("gemini-3.8-live"))
        .await
        .unwrap_err();
    assert_eq!(
        error.provider_error_kind(),
        Some(ProviderErrorKind::Authentication)
    );
    assert!(!error.retryable());
    peer.await.unwrap();
}

#[tokio::test]
async fn discovery_filters_models_using_the_route_method() {
    let (origin, peer) = spawn_mock_server(
        "HTTP/1.1 200 OK",
        "Content-Type: application/json\r\n",
        r#"{"models":[
            {"name":"models/gemini-3.8-flash","supportedGenerationMethods":["generateContent"]},
            {"name":"models/gemini-3.8-live","supportedGenerationMethods":["bidiGenerateContent"]},
            {"name":"models/text-embedding","supportedGenerationMethods":["embedContent"]}
        ]}"#,
    )
    .await;
    let models = adapter(
        format!("{origin}/gateway/v1beta/?tenant=test"),
        GeminiAdapterOptions::default(),
    )
    .list_models()
    .await
    .unwrap();
    let output = peer.await.unwrap();
    assert!(output.starts_with("GET /gateway/v1beta/models?tenant=test "));
    assert_eq!(
        models
            .iter()
            .map(|model| model.id.as_ref())
            .collect::<Vec<_>>(),
        ["gemini-3.8-flash"]
    );
}

#[tokio::test]
async fn live_times_out_when_the_setup_acknowledgement_never_arrives() {
    use std::time::Duration;

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let (release, hold) = tokio::sync::oneshot::channel::<()>();
    let peer = tokio::spawn(async move {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(socket).await.unwrap();
        let message = socket.next().await.unwrap().unwrap();
        assert!(message.into_text().unwrap().contains("setup"));
        hold.await.unwrap();
    });
    let adapter = adapter(
        format!("http://{address}/v1beta"),
        GeminiAdapterOptions {
            stream_mode: GeminiStreamMode::RealtimeWebSocket,
            ..Default::default()
        },
    )
    .with_live_timeout_policy(ProviderHttpClientConfig {
        timeout: Duration::from_secs(2),
        connect_timeout: Duration::from_millis(250),
    });
    let mut stream = adapter
        .complete_stream(request("gemini-3.8-live"))
        .await
        .unwrap();
    let error = stream.next().await.unwrap().unwrap_err();
    assert_eq!(
        error.provider_error_kind(),
        Some(ProviderErrorKind::Timeout)
    );
    assert!(error.retryable());
    assert!(error.to_string().contains("setup acknowledgement"));
    release.send(()).unwrap();
    peer.await.unwrap();
}

#[tokio::test]
async fn realtime_websocket_allows_active_frames_past_per_frame_timeout() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let peer = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let setup = socket.next().await.unwrap().unwrap();
        assert!(setup.into_text().unwrap().contains("setup"));
        socket
            .send(Message::Text(r#"{"setupComplete":{}}"#.into()))
            .await
            .unwrap();
        let content = socket.next().await.unwrap().unwrap();
        assert!(content.into_text().unwrap().contains("clientContent"));
        for (index, part) in ["one-", "two-", "three-", "four"].iter().enumerate() {
            tokio::time::sleep(std::time::Duration::from_millis(120)).await;
            let turn_complete = index == 3;
            socket
                .send(Message::Text(
                    json!({
                        "serverContent": {
                            "modelTurn": {"parts": [{"text": part}]},
                            "turnComplete": turn_complete,
                        }
                    })
                    .to_string()
                    .into(),
                ))
                .await
                .unwrap();
        }
        let _ = socket.close(None).await;
    });
    let adapter = adapter(
        format!("http://{address}/v1beta"),
        GeminiAdapterOptions {
            stream_mode: GeminiStreamMode::RealtimeWebSocket,
            ..Default::default()
        },
    )
    .with_live_timeout_policy(ProviderHttpClientConfig {
        timeout: std::time::Duration::from_millis(300),
        connect_timeout: std::time::Duration::from_secs(2),
    });
    let mut stream = adapter
        .complete_stream(request("gemini-3.8-live"))
        .await
        .unwrap();
    let mut text = String::new();
    let mut completed = false;
    while let Some(event) = stream.next().await {
        match event.unwrap() {
            CompletionStreamEvent::TextDelta { delta, .. } => text.push_str(&delta),
            CompletionStreamEvent::Completed { .. } => completed = true,
            _ => {}
        }
    }
    assert_eq!(text, "one-two-three-four");
    assert!(completed);
    peer.await.unwrap();
}
