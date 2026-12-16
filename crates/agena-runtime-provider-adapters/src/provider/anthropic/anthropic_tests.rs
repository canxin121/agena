use std::time::Duration;

use agena_domain::{AGENA_USER_AGENT, AttachmentItem};
use agena_provider::{
    AuthFlowContinueRequest, AuthFlowStartRequest, AuthFlowStep, AuthMethodDescriptor,
    AuthResolveRequest, AuthResolveResponse, CompletionFinishReason as Finish,
    CompletionInputProviderState, CompletionRequest, CompletionStreamEvent as Event,
    ProviderErrorKind as ErrorKind, ProviderNativeToolOutputBlock,
};
use futures_util::{StreamExt, TryStreamExt};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::{TcpListener, TcpStream},
};

use super::*;
use crate::test_support::TestAuth;
use agena_runtime_provider::ProviderAuthMethod;

const OPUS: &str = "claude-opus-5-5";
const LEGACY: &str = "claude-3-haiku-20240307";

fn adapter(base: &str, options: AnthropicAdapterOptions) -> AnthropicAdapter {
    AnthropicAdapter::new_managed_with_options(
        "anthropic",
        reqwest::Client::builder()
            .no_proxy()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap(),
        crate::test_support::api_key("test-secret"),
        base,
        OPUS,
        options,
    )
}

fn request(model: &str) -> CompletionRequest {
    serde_json::from_value(json!({
        "model":model,"messages":[{"role":"user","parts":[{"type":"text","text":"Give the answer."}]}],
    })).unwrap()
}

fn schema_request(model: &str) -> CompletionRequest {
    let mut request = request(model);
    request.response_format = Some(agena_provider::ResponseFormat::JsonSchema {
        name: "verdict".to_owned(),
        schema: json!({"type":"object","properties":{"ok":{"type":"boolean"}},"required":["ok"],"additionalProperties":false}),
        strict: Some(true),
    });
    request
}

fn message_start(model: &str) -> Value {
    json!({"type":"message_start","message":{"model":model,"usage":{"input_tokens":30,"output_tokens":0}}})
}

fn start(index: usize, content_block: Value) -> Value {
    json!({"type":"content_block_start","index":index,"content_block":content_block})
}

fn delta(index: usize, delta: Value) -> Value {
    json!({"type":"content_block_delta","index":index,"delta":delta})
}

fn close(index: usize) -> Value {
    json!({"type":"content_block_stop","index":index})
}

fn stop() -> Value {
    json!({"type":"message_stop"})
}

struct HttpReply {
    status: &'static str,
    content_type: &'static str,
    body: String,
}

fn json_reply(body: Value) -> HttpReply {
    HttpReply {
        status: "200 OK",
        content_type: "application/json",
        body: body.to_string(),
    }
}

fn sse_reply(events: impl IntoIterator<Item = Value>) -> HttpReply {
    let body = events
        .into_iter()
        .map(|event| {
            format!(
                "event: {}\ndata: {event}\n\n",
                event["type"].as_str().unwrap()
            )
        })
        .collect();
    HttpReply {
        status: "200 OK",
        content_type: "text/event-stream; charset=utf-8",
        body,
    }
}

struct ObservedRequest {
    path: String,
    headers: Vec<(String, String)>,
    body: Value,
}

impl ObservedRequest {
    fn values(&self, name: &str) -> Vec<&str> {
        self.headers
            .iter()
            .filter_map(|(key, value)| key.eq_ignore_ascii_case(name).then_some(value.as_str()))
            .collect()
    }
}

async fn read_request(listener: &TcpListener) -> (TcpStream, ObservedRequest) {
    let (mut socket, _) = tokio::time::timeout(Duration::from_secs(10), listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut bytes = Vec::new();
    let mut chunk = [0; 2048];
    let (head, start) = loop {
        let count = socket.read(&mut chunk).await.unwrap();
        assert_ne!(count, 0);
        bytes.extend_from_slice(&chunk[..count]);
        if let Some(end) = bytes.windows(4).position(|window| window == b"\r\n\r\n") {
            break (String::from_utf8(bytes[..end].to_vec()).unwrap(), end + 4);
        }
    };
    let mut lines = head.lines();
    let path = lines
        .next()
        .unwrap()
        .split_ascii_whitespace()
        .nth(1)
        .unwrap()
        .to_owned();
    let headers = lines
        .map(|line| {
            let (name, value) = line.split_once(':').unwrap();
            (name.to_owned(), value.trim().to_owned())
        })
        .collect::<Vec<_>>();
    let content_len = headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
        .map_or(0, |(_, value)| value.parse::<usize>().unwrap());
    while bytes.len() < start + content_len {
        let count = socket.read(&mut chunk).await.unwrap();
        assert_ne!(count, 0);
        bytes.extend_from_slice(&chunk[..count]);
    }
    let body = if content_len == 0 {
        Value::Null
    } else {
        serde_json::from_slice(&bytes[start..start + content_len]).unwrap()
    };
    (
        socket,
        ObservedRequest {
            path,
            headers,
            body,
        },
    )
}

async fn write_reply(mut socket: TcpStream, reply: HttpReply) {
    let head = format!(
        "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        reply.status,
        reply.content_type,
        reply.body.len(),
    );
    socket.write_all(head.as_bytes()).await.unwrap();
    socket.write_all(reply.body.as_bytes()).await.unwrap();
    socket.shutdown().await.unwrap();
}

async fn peer(replies: Vec<HttpReply>) -> (String, tokio::task::JoinHandle<Vec<ObservedRequest>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let mut requests = Vec::new();
        for reply in replies {
            let (socket, observed) = read_request(&listener).await;
            requests.push(observed);
            write_reply(socket, reply).await;
        }
        requests
    });
    (base, task)
}

#[test]
fn merges_configured_and_request_betas_and_keeps_singleton_headers() {
    let standard = adapter(
        "https://api.anthropic.com/v1",
        AnthropicAdapterOptions {
            auth_header: "X-Vendor-Proof".to_owned(),
            extra_beta_header: Some("extra, EFFORT-2025-11-24".to_owned()),
            override_beta_header: true,
            extra_headers: HashMap::from([
                ("Anthropic-Beta".to_owned(), "config-beta, extra".to_owned()),
                ("ANTHROPIC-Version".to_owned(), "wrong-version".to_owned()),
                ("X-VENDOR-PROOF".to_owned(), "wrong-key".to_owned()),
            ]),
            ..Default::default()
        },
    );
    let mut input = request(OPUS);
    input.request_override.headers = BTreeMap::from([
        (
            "Anthropic-BETA".to_owned(),
            "config-beta, request-beta".to_owned(),
        ),
        ("ANTHROPIC-VERSION".to_owned(), "wrong-version".to_owned()),
        ("x-VENDOR-proof".to_owned(), "wrong-key".to_owned()),
    ]);
    let prepared = standard.build_messages_request(input, true).unwrap();
    assert_eq!(prepared.headers["user-agent"], AGENA_USER_AGENT);
    assert_eq!(
        prepared.headers["anthropic-beta"],
        format!("{DEFAULT_ANTHROPIC_FEATURE_BETA_HEADER},extra,config-beta,request-beta")
    );
    assert_eq!(prepared.headers["anthropic-version"], ANTHROPIC_VERSION);
    assert!(!prepared.headers.contains_key("x-vendor-proof"));

    let copilot = adapter(
        DEFAULT_COPILOT_BASE_URL,
        AnthropicAdapterOptions {
            profile: AnthropicProfile::GithubCopilot,
            ..Default::default()
        },
    );
    let prepared = copilot
        .build_messages_request(request(OPUS), false)
        .unwrap();
    assert_eq!(prepared.headers["user-agent"], AGENA_USER_AGENT);
    assert_eq!(
        prepared.headers["anthropic-beta"],
        DEFAULT_COPILOT_ANTHROPIC_BETA_HEADER
    );
    assert_eq!(prepared.headers["x-initiator"], "user");
    assert!(!prepared.headers.contains_key("x-app"));
}

struct ProofAuth(AuthMethodDescriptor);

#[async_trait::async_trait]
impl ProviderAuthMethod for ProofAuth {
    fn descriptor(&self) -> &AuthMethodDescriptor {
        &self.0
    }

    async fn flow_start(&self, _: AuthFlowStartRequest) -> Result<AuthFlowStep, ProviderError> {
        unreachable!("the fixture only resolves request credentials")
    }

    async fn flow_continue(
        &self,
        _: AuthFlowContinueRequest,
    ) -> Result<AuthFlowStep, ProviderError> {
        unreachable!("the fixture only resolves request credentials")
    }

    async fn resolve(&self, req: AuthResolveRequest) -> Result<AuthResolveResponse, ProviderError> {
        let proof = if req.force_refresh { "second" } else { "first" };
        Ok(AuthResolveResponse {
            headers: BTreeMap::from([("x-vendor-proof".into(), proof.into())]),
            query_params: BTreeMap::new(),
            endpoint_override: None,
            expires_at_ms: None,
            principal_fingerprint: "fixture".into(),
            updated_credential_payload: None,
            updated_summary: None,
        })
    }
}

#[tokio::test]
async fn post_reuses_body_and_noncredential_headers_after_401_with_protected_custom_key() {
    let fixture = TestAuth::new();
    let mut descriptor = fixture
        .registry
        .get(&agena_provider::AuthMethodId::core_none())
        .unwrap()
        .descriptor()
        .clone();
    descriptor.id = "test.proof".parse().unwrap();
    descriptor.owner_plugin = Some("test".into());
    descriptor.supports_refresh = true;
    let credential = ManagedCredential::new(
        Arc::new(ProofAuth(descriptor)),
        fixture.vault.clone(),
        None,
        BTreeMap::new(),
        None,
    );
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!(
        "http://{}/tenant/v1?region=test",
        listener.local_addr().unwrap()
    );
    let task = tokio::spawn(async move {
        let (socket, first) = read_request(&listener).await;
        let mut rejection = json_reply(json!({"error":{"type":"authentication_error"}}));
        rejection.status = "401 Unauthorized";
        write_reply(socket, rejection).await;
        let (socket, second) = read_request(&listener).await;
        write_reply(
            socket,
            json_reply(json!({"model":OPUS,"stop_reason":"end_turn","content":[]})),
        )
        .await;
        [first, second]
    });

    let mut adapter = adapter(
        &base,
        AnthropicAdapterOptions {
            auth_header: "X-Vendor-Proof".to_owned(),
            ..Default::default()
        },
    );
    adapter.api_key = credential;
    let mut input = request(OPUS);
    input.request_override.headers.insert(
        "X-vendor-proof".to_owned(),
        "configured-override".to_owned(),
    );
    let output = adapter.complete(input).await.unwrap();
    assert_eq!(output.finish_reason, Some(Finish::Stop));
    let [first, second] = task.await.unwrap();
    assert_eq!(first.path, "/tenant/v1/messages?region=test");
    assert_eq!(first.path, second.path);
    assert_eq!(first.body, second.body);
    assert_eq!(first.values("x-vendor-proof"), ["first"]);
    assert_eq!(second.values("x-vendor-proof"), ["second"]);
    for observed in [first, second] {
        assert_eq!(observed.values("anthropic-version"), [ANTHROPIC_VERSION]);
    }
}

#[test]
fn modern_thinking_and_schema_share_output_config_on_both_message_transports() {
    let adapter = adapter("http://127.0.0.1:1/v1", Default::default());
    for (model, effort) in [(OPUS, "xhigh"), ("claude-haiku-5.5", "high")] {
        let mut request = schema_request(model);
        request.thinking = Some(agena_domain::ThinkingRequest::Effort {
            effort: agena_domain::ReasoningEffort::Xhigh,
        });
        request.temperature = Some(0.3);
        request.top_p = Some(0.8);
        request.top_k = Some(10);
        let normal = adapter
            .build_messages_request(request.clone(), false)
            .unwrap();
        let stream = adapter
            .build_messages_request(request.clone(), true)
            .unwrap();
        assert_eq!(stream.body["stream"], true);
        let mut streamed_body = (*stream.body).clone();
        streamed_body.as_object_mut().unwrap().remove("stream");
        assert_eq!(streamed_body, *normal.body);
        assert_eq!(
            normal.body["thinking"],
            json!({"type":"adaptive","display":"summarized"})
        );
        assert_eq!(normal.body["output_config"]["effort"], effort);
        assert_eq!(
            normal.body["output_config"]["format"]["type"],
            "json_schema"
        );
        assert_eq!(
            normal.body["output_config"]["format"]["schema"]["required"],
            json!(["ok"])
        );
        assert!(
            normal.headers["anthropic-beta"]
                .split(',')
                .any(|token| token == STRUCTURED_OUTPUTS_BETA),
            "structured outputs must advertise its beta: {:?}",
            normal.headers
        );
        for field in ["tool_choice", "tools", "temperature", "top_p", "top_k"] {
            assert!(
                normal.body.get(field).is_none(),
                "unexpected {field} on {model}"
            );
        }

        request.thinking = Some(agena_domain::ThinkingRequest::Disabled);
        let disabled = adapter.build_messages_request(request, false).unwrap();
        assert_eq!(disabled.body["thinking"], json!({"type":"disabled"}));
        assert!(disabled.body.get("temperature").is_none());
        assert!(!disabled.response.show_thinking);
    }

    let mut legacy = schema_request(LEGACY);
    legacy.thinking = Some(agena_domain::ThinkingRequest::Budget {
        budget_tokens: 1024,
    });
    assert!(matches!(
        adapter.build_messages_request(legacy, false),
        Err(ProviderError::Config(_))
    ));
    assert!(matches!(
        adapter.build_messages_request(schema_request("unverified-compat-model"), true),
        Err(ProviderError::Config(_))
    ));
}

#[tokio::test]
async fn copilot_uses_native_schema_when_its_models_endpoint_reports_support() {
    let (base, task) = peer(vec![json_reply(json!({"data":[
        {"id":"copilot-model","supported_endpoints":["/v1/messages"],
         "capabilities":{"supports":{"structured_outputs":true,"tool_calls":false},"limits":{"max_prompt_tokens":777}}}
    ]}))]).await;
    let copilot = adapter(
        &base,
        AnthropicAdapterOptions {
            profile: AnthropicProfile::GithubCopilot,
            ..Default::default()
        },
    );
    let models = copilot.list_models().await.unwrap();
    assert_eq!(models.len(), 1);
    assert_eq!(models[0].metadata.limits.max_input_tokens, Some(777));
    assert!(models[0].capabilities.tool_calling.is_unsupported());
    let prepared = copilot
        .build_messages_request(schema_request("copilot-model"), true)
        .unwrap();
    assert_eq!(
        prepared.body["output_config"]["format"]["type"],
        "json_schema"
    );
    assert!(prepared.body.get("tool_choice").is_none());
    assert_eq!(task.await.unwrap()[0].path, "/models");
}

#[test]
fn copilot_claude_uses_the_schema_tool_with_thinking_disabled() {
    let adapter = adapter(
        "http://127.0.0.1:1/v1",
        AnthropicAdapterOptions {
            profile: AnthropicProfile::GithubCopilot,
            ..Default::default()
        },
    );
    let mut input = schema_request(OPUS);
    input.thinking = Some(agena_domain::ThinkingRequest::Disabled);
    for stream in [false, true] {
        let prepared = adapter
            .build_messages_request(input.clone(), stream)
            .unwrap();
        assert_eq!(
            prepared.body["tool_choice"],
            json!({"type":"tool","name":"verdict"})
        );
        assert_eq!(
            prepared.body["tools"][0]["input_schema"]["required"],
            json!(["ok"])
        );
        assert!(prepared.body.pointer("/output_config/format").is_none());
        assert_eq!(prepared.response.synthetic_tool.as_deref(), Some("verdict"));
    }
    input.thinking = Some(agena_domain::ThinkingRequest::Effort {
        effort: agena_domain::ReasoningEffort::High,
    });
    assert!(matches!(
        adapter.build_messages_request(input, true),
        Err(ProviderError::Config(_))
    ));
}

#[test]
fn groups_parallel_calls_and_places_all_results_before_followup_text() {
    let adapter = adapter("http://127.0.0.1:1/v1", Default::default());
    let request = serde_json::from_value(json!({
        "model":OPUS, "messages":[
            {"role":"user","parts":[{"type":"text","text":"Run both."}]},
            {"role":"assistant","parts":[
                {"type":"reasoning","text":"Display-only summary."},
                {"type":"text","text":"Calling both."},
                {"type":"tool_call","id":"a","function":"tools_call","arguments_json":"{}"},
                {"type":"tool_result","tool_call_id":"a","function":"tools_call","status":"failed","output_json":"failure"},
                {"type":"tool_call","id":"b","function":"tools_call","arguments_json":"{}"},
                {"type":"tool_result","tool_call_id":"b","function":"tools_call","status":"cancelled","output_json":"cancelled",
                 "attachments":[{"kind":"image","mime":"image/png","source":{"type":"base64","data":"aW1hZ2U="}}]},
                {"type":"tool_call","id":"c","function":"tools_call","arguments_json":"{}"}
            ],"provider_state":{"anthropic_thinking_blocks":[{
                "type":"thinking","thinking":"Signed summary.","signature":"signature"
            }]}},
            {"role":"user","parts":[{"type":"text","text":"New instructions."}]},
            {"role":"tool","parts":[{"type":"tool_result","tool_call_id":"c","function":"tools_call","output_json":"success"}]}
        ],
    })).unwrap();
    let prepared = adapter.build_messages_request(request, true).unwrap();
    let messages = prepared.body["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[1]["role"], "assistant");
    let calls = messages[1]["content"].as_array().unwrap();
    assert_eq!(
        calls
            .iter()
            .map(|block| block["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["thinking", "text", "tool_use", "tool_use", "tool_use"]
    );
    assert_eq!(calls[0]["thinking"], "Signed summary.");
    assert_eq!(messages[2]["role"], "user");
    let results = messages[2]["content"].as_array().unwrap();
    assert_eq!(
        results
            .iter()
            .map(|block| block["type"].as_str().unwrap())
            .collect::<Vec<_>>(),
        ["tool_result", "tool_result", "tool_result", "text"]
    );
    assert_eq!(results[0]["tool_use_id"], "a");
    assert_eq!(results[0]["content"], "failure");
    assert_eq!(results[0]["is_error"], true);
    assert_eq!(results[1]["is_error"], true);
    assert_eq!(results[1]["content"][1]["type"], "image");
    assert_eq!(results[2]["tool_use_id"], "c");
    assert!(results[2].get("is_error").is_none());
    assert_eq!(results[3]["text"], "New instructions.");
    assert!(!prepared.body.to_string().contains("Display-only"));
}

#[test]
fn projects_native_media_references_and_detects_copilot_tool_result_images() {
    let standard = adapter("https://api.anthropic.com/v1", Default::default());
    let copilot = adapter(
        DEFAULT_COPILOT_BASE_URL,
        AnthropicAdapterOptions {
            profile: AnthropicProfile::GithubCopilot,
            ..Default::default()
        },
    );
    let image = json!({"kind":"image","mime":"image/png","source":{"type":"url","url":"https://example.test/image.png"}});
    let pdf =
        json!({"kind":"pdf","mime":"application/pdf","source":{"type":"file_id","id":"file_123"}});
    let validated = [
        serde_json::from_value::<AttachmentItem>(json!({
            "kind":"image","mime":"image/png","source":{"source":"url","url":"https://example.test/image.png"}
        }))
        .unwrap(),
        serde_json::from_value::<AttachmentItem>(json!({
            "kind":"pdf","mime":"application/pdf","source":{"source":"file_id","file_id":"file_123"}
        }))
        .unwrap(),
    ];
    let model = ModelId::new(OPUS);
    standard
        .validate_media_inputs_for_adapter(None, &model, &validated)
        .unwrap();
    assert!(matches!(
        copilot.validate_media_inputs_for_adapter(None, &model, &validated),
        Err(ProviderError::Config(_))
    ));
    let request = serde_json::from_value(json!({"model":OPUS,"messages":[{"role":"user","parts":[
        {"type":"attachment","attachment":image},{"type":"attachment","attachment":pdf}
    ]}]}))
    .unwrap();
    let wire = standard.build_messages_request(request, false).unwrap();
    assert_eq!(
        wire.body["messages"][0]["content"][0]["source"],
        json!({"type":"url","url":"https://example.test/image.png"})
    );
    assert_eq!(
        wire.body["messages"][0]["content"][1]["source"],
        json!({"type":"file","file_id":"file_123"})
    );

    let request = serde_json::from_value(json!({"model":OPUS,"messages":[
        {"role":"assistant","parts":[{"type":"tool_call","id":"image","function":"tools_call","arguments_json":"{}"}]},
        {"role":"tool","parts":[{"type":"tool_result","tool_call_id":"image","function":"tools_call","output_json":"",
            "attachments":[{"kind":"image","mime":"image/png","source":{"type":"base64","data":"aW1hZ2U="}}]}]}
    ]})).unwrap();
    let wire = copilot.build_messages_request(request, true).unwrap();
    assert_eq!(wire.headers["copilot-vision-request"], "true");
    assert_eq!(wire.headers["x-initiator"], "agent");
    let tool_media = wire.body["messages"][1]["content"][0]["content"]
        .as_array()
        .unwrap();
    assert_eq!(tool_media.len(), 1);
    assert_eq!(tool_media[0]["source"]["data"], "aW1hZ2U=");
}

#[test]
fn cache_breakpoints_are_eligible_after_patching_and_respect_the_four_slot_limit() {
    let adapter = adapter("https://api.anthropic.com/v1", Default::default());
    let mut input = request(OPUS);
    let mark = json!({"type":"ephemeral"});
    input.request_override.body_patch.insert(
        "tools".to_owned(),
        json!([
            {"name":"a","cache_control":mark},{"name":"b","cache_control":mark},
            {"name":"c","cache_control":mark},{"name":"d","cache_control":mark},
            {"name":"e","cache_control":mark}
        ]),
    );
    input.request_override.body_patch.insert(
        "system".to_owned(),
        json!([
            {"type":"text", "text":"Policy."}, {"type":"text","text":"","cache_control":mark}
        ]),
    );
    let full = adapter.build_messages_request(input.clone(), true).unwrap();
    assert_eq!(
        full.body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|tool| tool.get("cache_control").is_some())
            .count(),
        4
    );
    assert!(full.body["tools"][4].get("cache_control").is_none());
    assert!(full.body["system"][1].get("cache_control").is_none());
    assert!(
        full.body["messages"][0]["content"][0]
            .get("cache_control")
            .is_none()
    );

    input.request_override.body_patch.remove("tools");
    let available = adapter.build_messages_request(input, false).unwrap();
    assert_eq!(available.body["system"][0]["cache_control"], mark);
    assert!(available.body["system"][1].get("cache_control").is_none());
    assert_eq!(
        available.body["messages"][0]["content"][0]["cache_control"],
        mark
    );
}

#[test]
fn cache_keeps_a_user_anchor_in_the_lookback_during_parallel_tool_turns() {
    use agena_provider::{CompletionInputPart, CompletionInputRun};
    let adapter = adapter("https://api.anthropic.com/v1", Default::default());
    let mut input = request(OPUS);
    let run: CompletionInputRun = serde_json::from_value(json!({
        "role":"assistant","parts":[]
    }))
    .unwrap();
    let mut run = run;
    for i in 0..25 {
        let id = format!("call_{i}");
        run.parts.push(CompletionInputPart::ToolCall {
            id: id.clone(),
            function: agena_domain::ToolApiFunction::Call.into(),
            arguments_json: "{}".to_owned(),
        });
        run.parts.push(CompletionInputPart::ToolResult {
            tool_call_id: id,
            function: agena_domain::ToolApiFunction::Call.into(),
            arguments_json: "{}".to_owned(),
            status: Default::default(),
            output_json: "ok".to_owned(),
            attachments: Vec::new(),
        });
    }
    input.turns.push(run);
    let short = adapter.build_messages_request(input.clone(), true).unwrap();
    assert_eq!(
        short.body["messages"][0]["content"][0]["cache_control"]["type"],
        "ephemeral"
    );
    assert_eq!(
        short.body["messages"][2]["content"][24]["cache_control"]["type"],
        "ephemeral"
    );

    // A long suffix of ordinary blocks needs another eligible anchor near
    // the tail even when the only user prefix has moved outside the window.
    input.turns.push(CompletionInputRun {
        role: agena_domain::Role::Assistant,
        parts: (0..30)
            .map(|i| CompletionInputPart::Text {
                text: format!("part {i}"),
            })
            .collect(),
        provider_state: Default::default(),
    });
    let long = adapter.build_messages_request(input, true).unwrap();
    let blocks = long.body["messages"][3]["content"].as_array().unwrap();
    let markers = blocks
        .iter()
        .enumerate()
        .filter_map(|(i, block)| block.get("cache_control").map(|_| i))
        .collect::<Vec<_>>();
    assert_eq!(markers, [28, 29]);
}

#[test]
fn extended_cache_ttl_breakpoints_advertise_their_beta() {
    let adapter = adapter("https://api.anthropic.com/v1", Default::default());
    let mut input = request(OPUS);
    input.request_override.body_patch.insert(
        "tools".to_owned(),
        json!([{"name":"read_file","cache_control":{"type":"ephemeral","ttl":"1h"}}]),
    );
    let prepared = adapter.build_messages_request(input, false).unwrap();
    assert!(
        prepared.headers["anthropic-beta"]
            .split(',')
            .any(|token| token == EXTENDED_CACHE_TTL_BETA),
        "1h cache TTL must advertise its beta: {:?}",
        prepared.headers
    );
}

#[tokio::test]
async fn consumes_legacy_schema_tool_in_json_and_sse_without_prose_or_client_tools() {
    let (base, fixture) = peer(vec![
        json_reply(json!({"model":LEGACY,"stop_reason":"tool_use","content":[
            {"type":"text","text":"Prose to discard"},
            {"type":"tool_use","id":"json","name":"verdict","input":{"ok":true}},
            {"type":"text","text":"More prose"}
        ]})),
        sse_reply([
            message_start(LEGACY),
            start(0, json!({"type":"text","text":"Prose to discard"})),
            delta(0, json!({"type":"text_delta","text":" continued"})),
            close(0),
            start(
                1,
                json!({"type":"tool_use","id":"sse","name":"verdict","input":{}}),
            ),
            delta(
                1,
                json!({"type":"input_json_delta","partial_json":"{\"ok\":"}),
            ),
            delta(1, json!({"type":"input_json_delta","partial_json":"true}"})),
            close(1),
            start(2, json!({"type":"text","text":"More prose"})),
            close(2),
            json!({"type":"message_delta","delta":{"stop_reason":"tool_use"}}),
            stop(),
        ]),
    ])
    .await;
    let adapter = adapter(&base, Default::default());
    let json = adapter.complete(schema_request(LEGACY)).await.unwrap();
    assert_eq!(json.text, "{\"ok\":true}");
    assert!(json.tool_calls.is_empty());
    assert_eq!(json.finish_reason, Some(Finish::Stop));
    assert!(
        json.provider_metadata
            .unwrap()
            .get("anthropic_thinking_blocks")
            .is_none()
    );

    let events: Vec<_> = adapter
        .complete_stream(schema_request(LEGACY))
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert!(
        matches!(events.as_slice(), [Event::TextDelta { delta, .. }, Event::Completed { finish_reason: Some(Finish::Stop), end_turn: Some(true), .. }]
        if delta == "{\"ok\":true}")
    );
    let observed = fixture.await.unwrap();
    for request in observed {
        assert_eq!(
            request.body["tool_choice"],
            json!({"type":"tool","name":"verdict"})
        );
        assert_eq!(request.body["tools"][0]["name"], "verdict");
    }
}

#[tokio::test]
async fn legacy_schema_checks_tool_identity_before_exposing_any_output() {
    let (base, fixture) = peer(vec![sse_reply([
        message_start(LEGACY),
        start(0, json!({"type":"text","text":"Do not emit this"})),
        close(0),
        start(
            1,
            json!({"type":"tool_use","id":"id","name":"tools_call","input":{}}),
        ),
        close(1),
        stop(),
    ])])
    .await;
    let adapter = adapter(&base, Default::default());
    let mut stream = adapter
        .complete_stream(schema_request(LEGACY))
        .await
        .unwrap();
    let error = stream.next().await.unwrap().unwrap_err();
    assert_eq!(
        error.provider_error_kind(),
        Some(ErrorKind::MalformedResponse)
    );
    assert!(error.to_string().contains("unexpected tool"));
    assert!(stream.next().await.is_none());
    fixture.await.unwrap();
}

#[tokio::test]
async fn stream_preserves_ordered_signed_content_citations_and_serving_model_for_replay() {
    let first = json!({"type":"web_search_result_location","url":"https://one.test","title":"One","cited_text":"from text"});
    let second = json!({"type":"web_search_result_location","url":"https://two.test","title":"Two","cited_text":"from delta"});
    let (base, fixture) = peer(vec![sse_reply([
        message_start("claude-opus-5-5-serving"),
        start(0, json!({"type":"text","text":"Starting ","citations":[first]})),
        delta(0, json!({"type":"text_delta","text":"now"})),
        delta(0, json!({"type":"citations_delta","citation":second})), close(0),
        start(1, json!({"type":"thinking","thinking":"Signed "})),
        delta(1, json!({"type":"thinking_delta","thinking":"thinking"})),
        delta(1, json!({"type":"signature_delta","signature":"sig"})), close(1),
        start(2, json!({"type":"redacted_thinking","data":"opaque"})), close(2),
        start(3, json!({"type":"tool_use","id":"call","name":"tools_call","input":{}})), close(3),
        start(4, json!({"type":"text","text":"after"})), close(4),
        json!({"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":10}}),
        stop(),
    ])]).await;
    let adapter = adapter(&base, Default::default());
    let events: Vec<_> = adapter
        .complete_stream(request(OPUS))
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    let text = events
        .iter()
        .filter_map(|event| match event {
            Event::TextDelta { delta, .. } => Some(delta.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>();
    assert_eq!(text, ["Starting ", "now", "after"]);
    assert!(
        events
            .iter()
            .any(|event| matches!(event, Event::ThinkingDelta { delta, .. } if delta == "Signed "))
    );
    assert!(events.iter().any(|event| matches!(
        event, Event::ToolCallSnapshot { id: Some(id), arguments_json, authoritative: true, .. }
        if id == "call" && arguments_json == "{}"
    )));
    let Some(Event::Completed {
        model,
        finish_reason,
        end_turn,
        provider_metadata: Some(metadata),
        usage: Some(usage),
        ..
    }) = events.last()
    else {
        panic!("missing completion")
    };
    assert_eq!(model.as_ref(), "claude-opus-5-5-serving");
    assert_eq!(*finish_reason, Some(Finish::ToolCalls));
    assert_eq!(*end_turn, Some(false));
    assert_eq!(usage.input_tokens, 30);
    assert_eq!(usage.output_tokens, 10);
    assert_eq!(metadata["serving_model"], "claude-opus-5-5-serving");
    assert_eq!(metadata["citations"], json!([first, second]));
    let ordered = &metadata["anthropic_thinking_blocks"];
    assert_eq!(
        ordered,
        &json!([
            {"type":"text","text":"Starting now","citations":[first, second]},
            {"type":"thinking","thinking":"Signed thinking","signature":"sig"},
            {"type":"redacted_thinking","data":"opaque"},
            {"type":"tool_use","id":"call","name":"tools_call","input":{}},
            {"type":"text","text":"after"}
        ])
    );

    let mut next = request(OPUS);
    let mut run: agena_provider::CompletionInputRun = serde_json::from_value(json!({
        "role":"assistant","parts":[
            {"type":"text","text":"Starting now"},
            {"type":"reasoning","text":"Signed thinking"},
            {"type":"tool_call","id":"call","function":"tools_call","arguments_json":"{}"},
            {"type":"tool_result","tool_call_id":"call","function":"tools_call","output_json":"done"},
            {"type":"text","text":"after"}
        ]
    })).unwrap();
    run.provider_state =
        serde_json::from_value::<CompletionInputProviderState>(metadata.clone()).unwrap();
    next.turns.push(run);
    let prepared = adapter.build_messages_request(next, true).unwrap();
    let assistant = &prepared.body["messages"][1]["content"];
    assert_eq!(assistant, ordered);
    assert_eq!(
        prepared.body["messages"][2]["content"][0]["tool_use_id"],
        "call"
    );
    fixture.await.unwrap();
}

#[tokio::test]
async fn patched_thinking_display_hides_thinking_events_but_keeps_signature() {
    let (base, fixture) = peer(vec![sse_reply([
        message_start(OPUS),
        start(0, json!({"type":"thinking","thinking":"hidden"})),
        delta(0, json!({"type":"thinking_delta","thinking":" summary"})),
        delta(0, json!({"type":"signature_delta","signature":"sig"})),
        close(0),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"}}),
        stop(),
    ])])
    .await;
    let adapter = adapter(&base, Default::default());
    let mut input = request(OPUS);
    input.request_override.body_patch.insert(
        "thinking".to_owned(),
        json!({"type":"adaptive","display":"omitted"}),
    );
    let events: Vec<_> = adapter
        .complete_stream(input)
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    let [
        Event::Completed {
            provider_metadata: Some(metadata),
            end_turn: Some(true),
            ..
        },
    ] = events.as_slice()
    else {
        panic!("expected only completion, got {events:?}")
    };
    assert_eq!(
        metadata["anthropic_thinking_blocks"][0],
        json!({
            "type":"thinking","thinking":"hidden summary","signature":"sig"
        })
    );
    assert_eq!(
        fixture.await.unwrap()[0].body["thinking"]["display"],
        "omitted"
    );
}

#[tokio::test]
async fn parses_hosted_search_args_results_errors_and_server_usage_without_client_tools() {
    let (base, fixture) = peer(vec![sse_reply([
        message_start(OPUS),
        start(0, json!({"type":"server_tool_use","id":"search","name":"web_search","input":{}})),
        delta(0, json!({"type":"input_json_delta","partial_json":"{\"query\":"})),
        delta(0, json!({"type":"input_json_delta","partial_json":"\"Rust docs\"}"})), close(0),
        start(1, json!({"type":"web_search_tool_result","tool_use_id":"search","content":[
            {"type":"web_search_result","title":"Rust","url":"https://rust.test","encrypted_content":"opaque"}
        ]})), close(1),
        start(2, json!({"type":"server_tool_use","id":"failed","name":"web_search","input":{"query":"missing"}})), close(2),
        start(3, json!({"type":"web_search_tool_result","tool_use_id":"failed","content":{
            "type":"web_search_tool_result_error","error_code":"unavailable"
        }})), close(3),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},
            "usage":{"output_tokens":10,"server_tool_use":{"web_search_requests":2}}}), stop(),
    ])]).await;
    let adapter = adapter(&base, Default::default());
    let mut input = request(OPUS);
    input.provider_native_tools = serde_json::from_value(json!({
        "routes":{"web_search":"provider_hosted"},
        "hosted":{"web_search":{"allowed_domains":["rust.test"],"provider_options":{"max_uses":3}}}
    }))
    .unwrap();
    adapter
        .validate_provider_native_tools_request(None, &input)
        .unwrap();
    let events: Vec<_> = adapter
        .complete_stream(input)
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert!(matches!(events.as_slice(), [
        Event::ProviderNativeToolCallStarted { stream_key: started, .. },
        Event::ProviderNativeToolCallCompleted { stream_key: completed, invocation, blocks, failure: None, .. },
        Event::ProviderNativeToolCallStarted { .. },
        Event::ProviderNativeToolCallCompleted { failure: Some(_), .. },
        Event::Completed { finish_reason: Some(Finish::Stop), usage: Some(usage), .. }
    ] if started == "hosted:search" && started == completed
        && invocation.input.get("query").and_then(|item| item.as_text()) == Some("Rust docs")
        && matches!(blocks.as_slice(), [ProviderNativeToolOutputBlock::SearchResults { query: Some(query), results }]
            if query == "Rust docs" && results[0].uri == "https://rust.test")
        && usage.server_tool_use_requests == 2));
    let observed = fixture.await.unwrap();
    assert_eq!(observed[0].body["tools"][0]["type"], "web_search_20250305");
    assert_eq!(observed[0].body["tools"][0]["max_uses"], 3);
}

#[tokio::test]
async fn compaction_is_enabled_by_beta_or_patch_and_round_trips_streamed_summary_and_billing() {
    let iterations = json!([
        {"type":"compaction","input_tokens":180000,"output_tokens":3500,"cache_creation_input_tokens":200,"cache_read_input_tokens":300},
        {"type":"message","input_tokens":23000,"output_tokens":1000,"cache_creation_input_tokens":9,"cache_read_input_tokens":5}
    ]);
    let context = json!({"applied_edits":[{"type":COMPACTION_EDIT}]});
    let (base, fixture) = peer(vec![sse_reply([
        message_start(OPUS),
        start(0, json!({"type":"compaction","content":null})),
        delta(0, json!({"type":"compaction_delta","content":"Summary ","encrypted_content":"opaque"})),
        delta(0, json!({"type":"compaction_delta","content":"body"})),
        delta(0, json!({"type":"signature_delta","signature":"compaction-sig"})), close(0),
        json!({"type":"message_delta","delta":{"stop_reason":"compaction"},"context_management":context,
            "usage":{"input_tokens":23000,"output_tokens":1000,"cache_creation_input_tokens":9,
                "cache_read_input_tokens":5,"server_tool_use":{"web_search_requests":1},"iterations":iterations}}),
        stop(),
    ])]).await;
    let adapter = adapter(&base, Default::default());
    let mut input = request(OPUS);
    input
        .request_override
        .headers
        .insert("Anthropic-Beta".to_owned(), COMPACTION_BETA.to_owned());
    let events: Vec<_> = adapter
        .complete_stream(input)
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    let [
        Event::Completed {
            finish_reason: Some(Finish::PauseTurn),
            end_turn: Some(false),
            provider_metadata: Some(metadata),
            usage: Some(usage),
            ..
        },
    ] = events.as_slice()
    else {
        panic!("unexpected compaction events: {events:?}")
    };
    assert_eq!(usage.requests, 1);
    assert_eq!(usage.input_tokens, 203000);
    assert_eq!(usage.output_tokens, 4500);
    assert_eq!(usage.cache_write_tokens, 209);
    assert_eq!(usage.cache_read_tokens, 305);
    assert_eq!(usage.server_tool_use_requests, 1);
    assert_eq!(usage.request_usage_snapshot().input_tokens, 23000);
    assert_eq!(metadata["context_management"], context);
    let saved = json!({"type":"compaction","content":"Summary body","encrypted_content":"opaque","signature":"compaction-sig"});
    assert_eq!(metadata["anthropic_thinking_blocks"], json!([saved]));
    let observed = fixture.await.unwrap();
    assert_eq!(observed[0].values("anthropic-beta"), [COMPACTION_BETA]);
    assert_eq!(
        observed[0].body["context_management"]["edits"][0]["type"],
        COMPACTION_EDIT
    );

    let mut followup = request(OPUS);
    followup.turns.push(agena_provider::CompletionInputRun {
        role: agena_domain::Role::Assistant,
        parts: Vec::new(),
        provider_state: serde_json::from_value(metadata.clone()).unwrap(),
    });
    let disabled = adapter
        .build_messages_request(followup.clone(), true)
        .unwrap();
    assert_eq!(disabled.body["messages"].as_array().unwrap().len(), 1);
    followup.request_override.body_patch.insert(
        "context_management".to_owned(),
        json!({"edits":[{"type":COMPACTION_EDIT,"pause_after_compaction":true}]}),
    );
    let enabled = adapter.build_messages_request(followup, true).unwrap();
    assert_eq!(enabled.headers[BETA_HEADER], COMPACTION_BETA);
    assert_eq!(
        enabled.body["context_management"]["edits"][0]["pause_after_compaction"],
        true
    );
    let mut replayed = enabled.body["messages"][1]["content"][0].clone();
    replayed.as_object_mut().unwrap().remove("cache_control");
    assert_eq!(replayed, saved);
}

#[tokio::test]
async fn empty_end_turn_json_keeps_usage_and_sends_only_one_request() {
    let (base, fixture) = peer(vec![json_reply(json!({
        "model":"served-model","stop_reason":"end_turn","content":[],
        "usage":{"input_tokens":18,"output_tokens":2,"server_tool_use":{"web_search_requests":1}}
    }))])
    .await;
    let response = adapter(&base, Default::default())
        .complete(request(OPUS))
        .await
        .unwrap();
    assert_eq!(response.model.as_ref(), "served-model");
    assert_eq!(response.text, "");
    assert_eq!(response.finish_reason, Some(Finish::Stop));
    let usage = response.usage.unwrap();
    assert_eq!(usage.input_tokens, 18);
    assert_eq!(usage.output_tokens, 2);
    assert_eq!(usage.server_tool_use_requests, 1);
    let observed = fixture.await.unwrap();
    assert_eq!(observed.len(), 1);
    assert!(observed[0].body.get("stream").is_none());
}

#[tokio::test]
async fn normalizes_vendor_stop_reasons_and_preserves_stop_sequence() {
    let cases = [
        ("pause_turn", Finish::PauseTurn, false),
        (
            "model_context_window_exceeded",
            Finish::ContextWindowExceeded,
            true,
        ),
        ("refusal", Finish::Refusal, true),
        ("stop_sequence", Finish::Stop, true),
        ("max_tokens", Finish::Length, true),
        ("end_turn", Finish::Stop, true),
    ];
    let replies = cases.iter().flat_map(|(reason, _, _)| {
        let sequence = (*reason == "stop_sequence").then_some(" END ");
        [
            json_reply(json!({"model":OPUS,"stop_reason":reason,"stop_sequence":sequence,
                "content": [{"type":"text","text":"prefix"}]})),
            sse_reply([message_start(OPUS),
                json!({"type":"message_delta","delta":{"stop_reason":reason,"stop_sequence":sequence}}), stop()]),
        ]
    }).collect();
    let (base, fixture) = peer(replies).await;
    let adapter = adapter(&base, Default::default());
    for (reason, expected, end) in cases {
        let response = adapter.complete(request(OPUS)).await.unwrap();
        assert_eq!(response.finish_reason, Some(expected.clone()), "{reason}");
        assert_eq!(
            response.provider_metadata.as_ref().unwrap()["end_turn"],
            end
        );
        let events: Vec<_> = adapter
            .complete_stream(request(OPUS))
            .await
            .unwrap()
            .try_collect()
            .await
            .unwrap();
        let [
            Event::Completed {
                finish_reason,
                end_turn,
                provider_metadata: Some(metadata),
                ..
            },
        ] = events.as_slice()
        else {
            panic!("unexpected events: {events:?}")
        };
        assert_eq!(*finish_reason, Some(expected), "{reason}");
        assert_eq!(*end_turn, Some(end), "{reason}");
        if reason == "stop_sequence" {
            assert_eq!(
                response.provider_metadata.unwrap()["stop_sequence"],
                " END "
            );
            assert_eq!(metadata["stop_sequence"], " END ");
        }
    }
    fixture.await.unwrap();
}

#[tokio::test]
async fn pause_with_pending_server_tool_remains_replayable_without_a_dangling_hosted_event() {
    let (base, fixture) = peer(vec![sse_reply([
        message_start(OPUS),
        start(0, json!({"type":"server_tool_use","id":"pause","name":"web_search","input":{"query":"example"}})),
        close(0), json!({"type":"message_delta","delta":{"stop_reason":"pause_turn"}}), stop(),
    ])]).await;
    let adapter = adapter(&base, Default::default());
    let events: Vec<_> = adapter
        .complete_stream(request(OPUS))
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    let [
        Event::Completed {
            finish_reason: Some(Finish::PauseTurn),
            end_turn: Some(false),
            provider_metadata: Some(metadata),
            ..
        },
    ] = events.as_slice()
    else {
        panic!("unexpected events: {events:?}")
    };
    assert_eq!(
        metadata["anthropic_thinking_blocks"][0]["type"],
        "server_tool_use"
    );
    assert_eq!(
        metadata["anthropic_thinking_blocks"][0]["input"]["query"],
        "example"
    );
    fixture.await.unwrap();
}

#[tokio::test]
async fn classifies_nested_sse_error_types_without_echoing_provider_diagnostics() {
    let cases = [
        ("overloaded_error", ErrorKind::Unavailable, true),
        ("rate_limit_error", ErrorKind::RateLimited, true),
        ("invalid_request_error", ErrorKind::InvalidRequest, false),
        ("authentication_error", ErrorKind::Authentication, false),
    ];
    let replies = cases.iter().map(|(kind, _, _)| sse_reply([
        message_start(OPUS),
        json!({"type":"error","error":{"type":kind,"message":"private upstream diagnostic"}}),
        stop(),
    ])).collect();
    let (base, fixture) = peer(replies).await;
    let adapter = adapter(&base, Default::default());
    for (kind, expected, retryable) in cases {
        let mut stream = adapter.complete_stream(request(OPUS)).await.unwrap();
        let error = stream.next().await.unwrap().unwrap_err();
        assert_eq!(error.provider_error_kind(), Some(expected), "{kind}");
        assert_eq!(error.retryable(), retryable, "{kind}");
        assert!(!error.to_string().contains("private upstream diagnostic"));
        assert!(stream.next().await.is_none());
    }
    fixture.await.unwrap();
}

#[tokio::test]
async fn enforces_content_block_lifecycle_and_requires_message_stop_on_clean_eof() {
    let text = || start(0, json!({"type":"text","text":"first"}));
    let update = || delta(0, json!({"type":"text_delta","text":" next"}));
    let replies = vec![
        sse_reply([message_start(OPUS), update(), stop()]),
        sse_reply([message_start(OPUS), text(), text(), stop()]),
        sse_reply([message_start(OPUS), text(), close(0), update(), stop()]),
        sse_reply([message_start(OPUS), text(), close(0), close(0), stop()]),
        sse_reply([
            message_start(OPUS),
            text(),
            delta(0, json!({"type":"thinking_delta","thinking":"mismatch"})),
            stop(),
        ]),
        sse_reply([
            message_start(OPUS),
            start(4, json!({"type":"thinking","thinking":""})),
            stop(),
        ]),
        sse_reply([message_start(OPUS), text(), close(0)]),
        sse_reply([
            message_start(OPUS),
            json!({"type":"content_block_stop"}),
            stop(),
        ]),
    ];
    let (base, fixture) = peer(replies).await;
    let adapter = adapter(&base, Default::default());
    for expected in [
        "not open",
        "started twice",
        "not open",
        "not open",
        "does not match",
        "open content block",
        "closed before a terminal response event",
        "invalid SSE JSON",
    ] {
        let mut stream = adapter.complete_stream(request(OPUS)).await.unwrap();
        loop {
            match stream.next().await {
                Some(Err(error)) => {
                    assert_eq!(
                        error.provider_error_kind(),
                        Some(ErrorKind::MalformedResponse)
                    );
                    assert!(error.retryable());
                    assert!(error.to_string().contains(expected), "{error}");
                    break;
                }
                Some(Ok(Event::Completed { .. })) | None => panic!("expected {expected}"),
                Some(Ok(_)) => {}
            }
        }
    }
    fixture.await.unwrap();
}

#[tokio::test]
async fn rejects_non_sse_content_type_and_blank_serving_models() {
    let (base, fixture) = peer(vec![
        json_reply(json!({"model":OPUS})),
        json_reply(json!({"model":"  ","stop_reason":"end_turn"})),
        sse_reply([message_start(" "), stop()]),
    ])
    .await;
    let adapter = adapter(&base, Default::default());
    let Err(error) = adapter.complete_stream(request(OPUS)).await else {
        panic!("accepted JSON for SSE")
    };
    assert_eq!(
        error.provider_error_kind(),
        Some(ErrorKind::MalformedResponse)
    );
    assert!(error.to_string().contains("text/event-stream"));

    let error = adapter.complete(request(OPUS)).await.unwrap_err();
    assert_eq!(
        error.provider_error_kind(),
        Some(ErrorKind::MalformedResponse)
    );
    assert!(error.to_string().contains("blank model id"));

    let error = adapter
        .complete_stream(request(OPUS))
        .await
        .unwrap()
        .next()
        .await
        .unwrap()
        .unwrap_err();
    assert_eq!(
        error.provider_error_kind(),
        Some(ErrorKind::MalformedResponse)
    );
    assert!(error.to_string().contains("blank model id"));
    fixture.await.unwrap();
}

#[tokio::test]
async fn rejects_streams_ending_without_a_non_empty_stop_reason() {
    let replies = vec![
        sse_reply([
            message_start(OPUS),
            start(0, json!({"type":"text","text":"secret-body-text"})),
            close(0),
            stop(),
        ]),
        sse_reply([
            message_start(OPUS),
            json!({"type":"message_delta","delta":{"stop_reason":""}}),
            stop(),
        ]),
        sse_reply([
            message_start(OPUS),
            json!({"type":"message_delta","delta":{"stop_reason":null}}),
            stop(),
        ]),
        sse_reply([
            message_start(OPUS),
            json!({"type":"message_delta","delta":{"stop_reason":"   "}}),
            stop(),
        ]),
    ];
    let (base, fixture) = peer(replies).await;
    let adapter = adapter(&base, Default::default());
    for (expected_deltas, expected_raw) in [(0, 4), (1, 3), (1, 3), (1, 3)] {
        let mut stream = adapter.complete_stream(request(OPUS)).await.unwrap();
        let error = loop {
            match stream.next().await {
                Some(Err(error)) => break error,
                Some(Ok(Event::Completed { .. })) | None => {
                    panic!("expected incomplete stream error")
                }
                Some(Ok(_)) => {}
            }
        };
        assert_eq!(
            error.provider_error_kind(),
            Some(ErrorKind::MalformedResponse)
        );
        assert!(error.retryable());
        let message = error.to_string();
        assert!(
            message.contains("Anthropic stream ended without stop_reason ("),
            "{message}"
        );
        assert!(
            message.contains(&format!("message_delta_count={expected_deltas}")),
            "{message}"
        );
        assert!(
            message.contains(&format!("raw_event_count={expected_raw}")),
            "{message}"
        );
        assert!(!message.contains("secret-body-text"), "{message}");
        assert!(stream.next().await.is_none());
    }
    fixture.await.unwrap();
}

#[tokio::test]
async fn accepts_valid_stop_reason_after_earlier_null_or_empty_message_delta() {
    let (base, fixture) = peer(vec![sse_reply([
        message_start(OPUS),
        start(0, json!({"type":"text","text":"Hello"})),
        close(0),
        json!({"type":"message_delta","delta":{"stop_reason":null}}),
        json!({"type":"message_delta","delta":{"stop_reason":""}}),
        json!({"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":4}}),
        stop(),
    ])])
    .await;
    let adapter = adapter(&base, Default::default());
    let events: Vec<_> = adapter
        .complete_stream(request(OPUS))
        .await
        .unwrap()
        .try_collect()
        .await
        .unwrap();
    assert!(matches!(
        events.as_slice(),
        [
            Event::TextDelta { delta, .. },
            Event::Completed {
                finish_reason: Some(Finish::Stop),
                end_turn: Some(true),
                usage: Some(usage),
                ..
            }
        ] if delta == "Hello" && usage.output_tokens == 4
    ));
    fixture.await.unwrap();
}
