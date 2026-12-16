use agena_domain::{CapabilitySupport, ProviderId, ToolApiFunction};
use agena_plugin_host::sdk::CancellationToken;
use agena_provider::{
    AuthFlowContinueRequest, AuthFlowStartRequest, AuthFlowStep, AuthMethodDescriptor,
    AuthMethodId, AuthResolveRequest, AuthResolveResponse, AuthSignRequest, AuthSignResponse,
    CompletionStreamEvent as Event, CompletionToolCall, ProviderErrorKind as Kind,
};
use agena_runtime_provider::{
    ProviderAuthMethod, ProviderRequestHeaderHook, with_request_header_hook,
};
use futures_util::{StreamExt, TryStreamExt};
use http::header::HeaderMap;
use reqwest::{Method, StatusCode, Url};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    ops::Deref,
    pin::Pin,
    sync::Mutex,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, SystemTime},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    task::JoinHandle,
};

use super::*;
use crate::test_support::{TestAuth, client, summary};

const NOVA: &str = "amazon.nova-micro-v1:0";
const CLAUDE: &str = "us.anthropic.claude-sonnet-4-5-20250929-v1:0";
const APPLICATION_PROFILE: &str =
    "arn:aws:bedrock:us-west-2:123456789012:application-inference-profile/opaque-claude";
const FOUNDATION_ARN: &str = "arn:aws:bedrock:us-west-2::foundation-model/amazon.nova-micro-v1:0";

fn credentials(key: &str, token: &str) -> Credentials {
    Credentials::new(key, "test-secret", Some(token.into()), None, "bedrock-test")
}

struct TestBedrock {
    adapter: AmazonBedrockAdapter,
    fixture: TestAuth,
}

impl Deref for TestBedrock {
    type Target = AmazonBedrockAdapter;

    fn deref(&self) -> &Self::Target {
        &self.adapter
    }
}

fn aws_payload(credentials: &Credentials) -> Value {
    json!({
        "kind":"static_keys",
        "access_key_id": credentials.access_key_id(),
        "secret_access_key": credentials.secret_access_key(),
        "session_token": credentials.session_token(),
    })
}

fn test_adapter(base_url: &str, region: &str, credentials: Option<Credentials>) -> TestBedrock {
    let fixture = TestAuth::new();
    let id = AuthMethodId::builtin_aws_sigv4();
    let credential_id = credentials.as_ref().map(|credentials| {
        fixture
            .vault
            .create_active(
                id.clone(),
                None,
                summary("AWS static keys"),
                credentials.access_key_id().into(),
                aws_payload(credentials),
            )
            .unwrap()
            .id
    });
    let credential = ManagedCredential::new(
        fixture.registry.get(&id).unwrap(),
        fixture.vault.clone(),
        credential_id,
        BTreeMap::from([("region".into(), json!(region))]),
        Some(base_url.into()),
    );
    let adapter = AmazonBedrockAdapter::new_managed_with_options(
        client(),
        credential,
        base_url,
        NOVA,
        AmazonBedrockAdapterOptions {
            region: region.into(),
            static_aws_credentials: credentials.is_some(),
            ..Default::default()
        },
    );
    TestBedrock { adapter, fixture }
}

fn adapter(base_url: &str) -> TestBedrock {
    test_adapter(
        base_url,
        "us-west-2",
        Some(credentials("test-access", "test-token")),
    )
}

struct RotatingAws {
    builtin: Arc<dyn ProviderAuthMethod>,
    initial: Value,
    replacement: Value,
    resolutions: Mutex<Vec<bool>>,
}

impl RotatingAws {
    fn inject(
        adapter: &mut TestBedrock,
        initial: Credentials,
        replacement: Credentials,
    ) -> Arc<Self> {
        let method = Arc::new(Self {
            builtin: adapter
                .fixture
                .registry
                .get(&AuthMethodId::builtin_aws_sigv4())
                .unwrap(),
            initial: aws_payload(&initial),
            replacement: aws_payload(&replacement),
            resolutions: Mutex::new(Vec::new()),
        });
        adapter.adapter.credential = ManagedCredential::new(
            method.clone(),
            adapter.fixture.vault.clone(),
            None,
            BTreeMap::from([("region".into(), json!("us-west-2"))]),
            None,
        );
        method
    }
}

#[async_trait]
impl ProviderAuthMethod for RotatingAws {
    fn descriptor(&self) -> &AuthMethodDescriptor {
        self.builtin.descriptor()
    }

    async fn flow_start(
        &self,
        request: AuthFlowStartRequest,
    ) -> Result<AuthFlowStep, ProviderError> {
        self.builtin.flow_start(request).await
    }

    async fn flow_continue(
        &self,
        request: AuthFlowContinueRequest,
    ) -> Result<AuthFlowStep, ProviderError> {
        self.builtin.flow_continue(request).await
    }

    async fn resolve(
        &self,
        mut request: AuthResolveRequest,
    ) -> Result<AuthResolveResponse, ProviderError> {
        self.resolutions.lock().unwrap().push(request.force_refresh);
        request.credential_payload = Some(if request.force_refresh {
            self.replacement.clone()
        } else {
            self.initial.clone()
        });
        self.builtin.resolve(request).await
    }

    async fn sign_request(
        &self,
        mut request: AuthSignRequest,
    ) -> Result<AuthSignResponse, ProviderError> {
        let refreshed = self
            .resolutions
            .lock()
            .unwrap()
            .iter()
            .any(|refresh| *refresh);
        request.credential_payload = Some(if refreshed {
            self.replacement.clone()
        } else {
            self.initial.clone()
        });
        self.builtin.sign_request(request).await
    }
}

fn request(model: &str) -> CompletionRequest {
    serde_json::from_value(json!({
        "model": model,
        "messages": [{"role": "user", "parts": [{"type": "text", "text": "Hello"}]}],
    }))
    .unwrap()
}

#[test]
fn bedrock_routes_preserve_model_ids_and_choose_the_regional_aws_endpoints() {
    for (region, suffix) in [
        ("eu-west-3", "amazonaws.com"),
        ("us-gov-west-1", "amazonaws.com"),
        ("cn-north-1", "amazonaws.com.cn"),
    ] {
        let adapter = test_adapter("", region, None);
        assert_eq!(
            adapter.runtime_url(None).unwrap().host_str(),
            Some(format!("bedrock-runtime.{region}.{suffix}").as_str())
        );
        assert_eq!(
            adapter.discovery_endpoint(None).unwrap(),
            (
                Url::parse(&format!("https://bedrock.{region}.{suffix}")).unwrap(),
                false,
            )
        );
        assert_eq!(
            adapter.completions_endpoint(None).unwrap().path(),
            "/openai/v1/chat/completions"
        );
        assert_eq!(adapter.default_model().as_ref(), NOVA);
        assert_eq!(adapter.route(NOVA), BedrockRoute::Converse);
        assert_eq!(adapter.route(CLAUDE), BedrockRoute::InvokeAnthropic);
        assert_eq!(adapter.route(APPLICATION_PROFILE), BedrockRoute::Converse);
        let url = adapter
            .model_endpoint(&ModelId::new(APPLICATION_PROFILE), "converse-stream", None)
            .unwrap();
        assert_eq!(url.path_segments().unwrap().count(), 3);
        assert!(
            url.path()
                .contains("application-inference-profile%2Fopaque-claude")
        );
        assert!(url.path().ends_with("/converse-stream"));
    }

    let aws_chat = adapter("https://bedrock-runtime.us-west-2.amazonaws.com/chat/completions");
    assert_eq!(aws_chat.route(NOVA), BedrockRoute::ChatCompletions);
    assert_eq!(
        aws_chat.completions_endpoint(None).unwrap().path(),
        "/openai/v1/chat/completions"
    );
    assert!(!aws_chat.discovery_endpoint(None).unwrap().1);

    let gateway = adapter("https://gateway.example.test/tenant/openai/v1?account=demo");
    assert_eq!(gateway.route(CLAUDE), BedrockRoute::ChatCompletions);
    assert_eq!(
        gateway.completions_endpoint(None).unwrap().as_str(),
        "https://gateway.example.test/tenant/openai/v1/chat/completions?account=demo",
    );
    let gateway = adapter("https://gateway.example.test/tenant/chat/completions/");
    assert_eq!(
        gateway.completions_endpoint(None).unwrap().path(),
        "/tenant/chat/completions"
    );
}

#[tokio::test]
async fn bedrock_converse_projects_ordered_input_and_decodes_nonstreaming_outputs() {
    let tool = ToolApiFunction::Call.function_name();
    let response = json!({
        "output": {"message": {"role": "assistant", "content": [
            {"reasoningContent": {"reasoningText": {"text": "next thought", "signature": "next-signature"}}},
            {"text": "I can help."},
            {"toolUse": {"toolUseId": "next-tool", "name": tool}},
        ]}},
        "stopReason": "tool_use",
        "usage": {"inputTokens": 100, "outputTokens": 20, "totalTokens": 152, "cacheReadInputTokens": 20,
            "cacheWriteInputTokens": 10, "cacheDetails": [{"ttl":"5m", "inputTokens":4}, {"ttl":"1h", "inputTokens":6}]},
        "metrics": {"latencyMs": 83},
        "trace": {"guardrail": {"action": "NONE"}},
        "additionalModelResponseFields": {"askedFor": true},
    });
    let (base, server) = peer([json_reply(response)]).await;
    let adapter = adapter(&base);
    let request: CompletionRequest = serde_json::from_value(json!({
        "model": NOVA,
        "system": "First instruction",
        "messages": [
            {"role":"system","parts":[{"type":"text","text":"Second instruction"}]},
            {"role":"user","parts":[
                {"type":"text","text":"Compare the attachments"},
                {"type":"attachment","attachment":{"kind":"image","mime":"image/png","source":{"type":"base64","data":"AQID"}}},
                {"type":"attachment","attachment":{"kind":"pdf","mime":"application/pdf","filename":"Q4.pdf","source":{"type":"base64","data":"BAU="}}},
                {"type":"attachment","attachment":{"kind":"video","mime":"video/mp4","source":{"type":"url","url":"s3://inputs/video.mp4"}}}
            ]},
            {"role":"assistant","parts":[
                {"type":"text","text":"First output"},
                {"type":"reasoning","text":"verified reasoning"},
                {"type":"tool_call","id":"call-1","function":tool,"arguments_json":"{\"a\":1}"}
            ],"provider_state":{"anthropic_thinking_blocks":[
                {"type":"thinking","thinking":"verified reasoning","signature":"signed-value","bedrock_content_block_index":1},
                {"type":"redacted_thinking","data":"AAH/","bedrock_content_block_index":2}
            ]}},
            {"role":"tool","parts":[
                {"type":"tool_result","tool_call_id":"call-1","function":tool,"status":"failed","output_json":"{\"error\":\"oops\"}",
                    "attachments":[{"kind":"image","mime":"image/webp","source":{"type":"base64","data":"Bg=="}}]}
            ]},
            {"role":"user","parts":[{"type":"text","text":"Keep going"}]}
        ],
        "tools": [{"name":tool,"description":"Call a tool","input_schema":{"type":"object"},"output_schema":{}}],
        "max_output_tokens":700, "temperature":0.25, "top_p":0.5, "top_k":7, "stop_sequences":["END"],
        "request_override":{"body_patch":{
            "toolConfig":{"toolChoice":{"tool":{"name":tool}}},
            "guardrailConfig":{"guardrailIdentifier":"guard123","guardrailVersion":"1","trace":"enabled","streamProcessingMode":"async"},
            "additionalModelRequestFields":{"inferenceConfig":{"topK":11},"custom":"value"},
            "additionalModelResponseFieldPaths":["/askedFor"]
        }}
    })).unwrap();

    let response = adapter.complete(request).await.unwrap();
    assert_eq!(response.provider_id, ProviderId::new(PROVIDER_ID));
    assert_eq!(response.model, ModelId::new(NOVA));
    assert_eq!(response.text, "I can help.");
    assert_eq!(response.reasoning_text.as_deref(), Some("next thought"));
    assert_eq!(
        response.finish_reason,
        Some(CompletionFinishReason::ToolCalls)
    );
    assert_eq!(
        response.tool_calls,
        [CompletionToolCall::Function {
            id: "next-tool".into(),
            name: tool.into(),
            arguments_json: "{}".into(),
        }]
    );
    let usage = response.usage.unwrap();
    assert_eq!(
        (
            usage.input_tokens,
            usage.output_tokens,
            usage.cache_read_tokens,
            usage.cache_write_tokens
        ),
        (100, 20, 20, 10)
    );
    assert_eq!(
        (
            usage.cache_write_5m_tokens,
            usage.cache_write_1h_tokens,
            usage.other_tokens,
            usage.total_tokens()
        ),
        (4, 6, 2, 152)
    );
    let metadata = response.provider_metadata.unwrap();
    assert_eq!(metadata["bedrock"]["metrics"]["latencyMs"], 83);
    assert_eq!(metadata["bedrock"]["trace"]["guardrail"]["action"], "NONE");
    assert_eq!(
        metadata["bedrock"]["additionalModelResponseFields"],
        json!({"askedFor":true})
    );
    assert_eq!(
        metadata["anthropic_thinking_blocks"],
        json!([
            {"type":"thinking","thinking":"next thought","signature":"next-signature","bedrock_content_block_index":0}
        ])
    );

    let [captured] = exact_requests(server).await;
    assert_eq!(captured.target, format!("POST /model/{NOVA}/converse"));
    assert_eq!(captured.header("accept"), JSON_CONTENT_TYPE);
    let body = captured.json();
    assert_eq!(
        body["system"],
        json!([
            {"text":"First instruction"},{"cachePoint":{"type":"default"}}
        ])
    );
    assert_eq!(
        body["messages"],
        json!([
            {"role":"user","content":[
                {"text":"<system-reminder>\nSecond instruction\n</system-reminder>"},
                {"text":"Compare the attachments"},
                {"image":{"format":"png","source":{"bytes":"AQID"}}},
                {"document":{"format":"pdf","name":"Document","source":{"bytes":"BAU="}}},
                {"video":{"format":"mp4","source":{"s3Location":{"uri":"s3://inputs/video.mp4"}}}}
            ]},
            {"role":"assistant","content":[
                {"text":"First output"},
                {"reasoningContent":{"reasoningText":{"text":"verified reasoning","signature":"signed-value"}}},
                {"reasoningContent":{"redactedContent":"AAH/"}},
                {"toolUse":{"toolUseId":"call-1","name":tool,"input":{"a":1}}}
            ]},
            {"role":"user","content":[
                {"toolResult":{"toolUseId":"call-1","status":"error","content":[
                    {"json":{"error":"oops"}},{"image":{"format":"webp","source":{"bytes":"Bg=="}}}
                ]}},
                {"text":"Keep going"},
                {"cachePoint":{"type":"default"}}
            ]}
        ])
    );
    assert_eq!(
        body["inferenceConfig"],
        json!({"maxTokens":700,"temperature":0.25,"topP":0.5,"stopSequences":["END"]})
    );
    assert_eq!(
        body["toolConfig"],
        json!({
            "toolChoice":{"tool":{"name":tool}},
            "tools":[{"toolSpec":{"name":tool,"description":"Call a tool","inputSchema":{"json":{"type":"object"}}}}]
        })
    );
    assert_eq!(
        body["guardrailConfig"],
        json!({"guardrailIdentifier":"guard123","guardrailVersion":"1","trace":"enabled"})
    );
    assert_eq!(
        body["additionalModelRequestFields"],
        json!({"inferenceConfig":{"topK":11},"custom":"value"})
    );
    assert_eq!(
        body["additionalModelResponseFieldPaths"],
        json!(["/askedFor"])
    );
}

#[test]
fn bedrock_converse_claude_sends_thinking_additional_model_fields() {
    let request: CompletionRequest = serde_json::from_value(json!({
        "model": "anthropic.claude-sonnet-4-5-20250929-v1:0",
        "messages": [{"role":"user","parts":[{"type":"text","text":"think"}]}],
        "max_output_tokens": 32000,
        "thinking": {"type":"effort","effort":"high"}
    }))
    .unwrap();
    let mut patch = BTreeMap::from([(
        "additionalModelRequestFields".to_owned(),
        json!({"custom": "value"}),
    )]);
    let built = super::converse::build_converse_request_for_test(
        &request,
        "anthropic.claude-sonnet-4-5-20250929-v1:0",
        &mut patch,
        false,
    )
    .unwrap();
    let body = built;
    assert_eq!(
        body["additionalModelRequestFields"],
        json!({"thinking":{"type":"enabled","budget_tokens":16000},"custom":"value"})
    );
}

#[test]
fn bedrock_converse_puts_tool_results_before_other_user_content() {
    let tool = ToolApiFunction::Call.function_name();
    let request: CompletionRequest = serde_json::from_value(json!({
        "model": "anthropic.claude-sonnet-4-5-20250929-v1:0",
        "messages": [
            {"role":"assistant","parts":[{"type":"tool_call","id":"call-1","function":tool,"arguments_json":"{}"}]},
            {"role":"user","parts":[
                {"type":"text","text":"Note before result"},
                {"type":"tool_result","tool_call_id":"call-1","function":tool,"output_json":"{}"}
            ]}
        ]
    }))
    .unwrap();
    let mut patch = BTreeMap::new();
    let body = super::converse::build_converse_request_for_test(
        &request,
        "anthropic.claude-sonnet-4-5-20250929-v1:0",
        &mut patch,
        false,
    )
    .unwrap();
    let content = body["messages"][1]["content"].as_array().unwrap();
    assert!(
        content[0].get("toolResult").is_some(),
        "toolResult must lead the user turn: {body}"
    );
    assert!(content[1].get("text").is_some());
}

#[tokio::test]
async fn bedrock_converse_stream_reassembles_reasoning_and_waits_for_final_metadata() {
    let tool = ToolApiFunction::Call.function_name();
    let payload = frames([
        ("messageStart", json!({"role":"assistant"})),
        (
            "contentBlockStart",
            json!({"contentBlockIndex":0,"start":{}}),
        ),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex":0,"delta":{"reasoningContent":{"text":"think "}}}),
        ),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex":0,"delta":{"reasoningContent":{"text":"later","signature":"sig-"}}}),
        ),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex":0,"delta":{"reasoningContent":{"signature":"end"}}}),
        ),
        ("contentBlockStop", json!({"contentBlockIndex":0})),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex":1,"delta":{"reasoningContent":{"redactedContent":"AAE="}}}),
        ),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex":1,"delta":{"reasoningContent":{"redactedContent":"/w=="}}}),
        ),
        ("contentBlockStop", json!({"contentBlockIndex":1})),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex":2,"delta":{"text":"I will check."}}),
        ),
        ("contentBlockStop", json!({"contentBlockIndex":2})),
        (
            "contentBlockStart",
            json!({"contentBlockIndex":3,"start":{"toolUse":{"toolUseId":"call-one","name":tool}}}),
        ),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex":3,"delta":{"toolUse":{"input":"{\"a\":"}}}),
        ),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex":3,"delta":{"toolUse":{"input":"7}"}}}),
        ),
        ("contentBlockStop", json!({"contentBlockIndex":3})),
        (
            "contentBlockStart",
            json!({"contentBlockIndex":4,"start":{"toolUse":{"toolUseId":"call-two","name":tool}}}),
        ),
        ("contentBlockStop", json!({"contentBlockIndex":4})),
        (
            "messageStop",
            json!({"stopReason":"tool_use","additionalModelResponseFields":{"test":"value"}}),
        ),
        (
            "metadata",
            json!({
                "usage":{"inputTokens":9,"outputTokens":4,"totalTokens":53,"cacheReadInputTokens":17,
                    "cacheWriteInputTokens":23,"cacheDetails":[{"ttl":"1h","inputTokens":17},{"ttl":"5m","inputTokens":6}]},
                "metrics":{"latencyMs":121}, "trace":{"guardrail":{"applied":true}},
                "performanceConfig":{"latency":"optimized"}, "serviceTier":{"type":"default"}
            }),
        ),
    ]);
    let (base, server) = peer([Reply::new("200 OK", EVENTSTREAM_CONTENT_TYPE, payload)]).await;
    let mut request = request(APPLICATION_PROFILE);
    request.request_override.body_patch.insert(
        "guardrailConfig".into(),
        json!({
            "guardrailIdentifier":"guard123","guardrailVersion":"1","streamProcessingMode":"async"
        }),
    );
    let stream = adapter(&base).complete_stream(request).await.unwrap();
    let events = stream.try_collect::<Vec<_>>().await.unwrap();
    assert!(matches!(events.first(), Some(Event::ThinkingDelta {delta, ..}) if delta == "think "));
    assert!(matches!(&events[1], Event::ThinkingDelta {delta, ..} if delta == "later"));
    assert!(matches!(&events[2], Event::TextDelta {delta, ..} if delta == "I will check."));
    let deltas = events
        .iter()
        .filter_map(|event| match event {
            Event::ToolCallDelta {
                stream_key,
                arguments_delta,
                ..
            } if stream_key == "idx:3" => Some(arguments_delta.as_str()),
            _ => None,
        })
        .collect::<String>();
    assert_eq!(deltas, r#"{"a":7}"#);
    let [
        ..,
        Event::ToolCallSnapshot {
            id: Some(id),
            arguments_json,
            authoritative: true,
            ..
        },
        Event::Completed {
            model,
            finish_reason,
            usage: Some(usage),
            provider_metadata: Some(metadata),
            ..
        },
    ] = events.as_slice()
    else {
        panic!("expected an empty tool snapshot followed by one terminal event: {events:?}");
    };
    assert_eq!(id, "call-two");
    assert_eq!(arguments_json, "{}");
    assert_eq!(model.as_ref(), APPLICATION_PROFILE);
    assert_eq!(*finish_reason, Some(CompletionFinishReason::ToolCalls));
    assert_eq!(
        (
            usage.input_tokens,
            usage.output_tokens,
            usage.total_tokens()
        ),
        (9, 4, 53)
    );
    assert_eq!(
        (
            usage.cache_read_tokens,
            usage.cache_write_tokens,
            usage.cache_write_1h_tokens,
            usage.cache_write_5m_tokens
        ),
        (17, 23, 17, 6)
    );
    assert_eq!(metadata["bedrock"]["metrics"]["latencyMs"], 121);
    assert_eq!(metadata["bedrock"]["usage"]["totalTokens"], 53);
    assert_eq!(metadata["bedrock"]["trace"]["guardrail"]["applied"], true);
    assert_eq!(
        metadata["bedrock"]["performanceConfig"]["latency"],
        "optimized"
    );
    assert_eq!(metadata["bedrock"]["serviceTier"]["type"], "default");
    assert_eq!(
        metadata["bedrock"]["additionalModelResponseFields"],
        json!({"test":"value"})
    );
    assert_eq!(
        metadata["anthropic_thinking_blocks"],
        json!([
            {"type":"thinking","thinking":"think later","signature":"sig-end","bedrock_content_block_index":0},
            {"type":"redacted_thinking","data":"AAH/","bedrock_content_block_index":1}
        ])
    );
    let [captured] = exact_requests(server).await;
    assert_eq!(
        captured.target,
        "POST /model/arn:aws:bedrock:us-west-2:123456789012:application-inference-profile%2Fopaque-claude/converse-stream"
    );
    assert_eq!(captured.header("accept"), EVENTSTREAM_CONTENT_TYPE);
    assert_eq!(
        captured.json()["guardrailConfig"]["streamProcessingMode"],
        "async"
    );
}

#[tokio::test]
async fn bedrock_converse_uses_nonstreaming_tool_calls_when_aws_disallows_streaming() {
    let tool = ToolApiFunction::Call.function_name();
    let unsupported = json!({"message":"This model doesn't support tool use in streaming mode."});
    for validation in [
        Reply::new(
            "400 Bad Request",
            JSON_CONTENT_TYPE,
            unsupported.to_string(),
        )
        .header("x-amzn-errortype", "ValidationException"),
        Reply::new(
            "200 OK",
            EVENTSTREAM_CONTENT_TYPE,
            frame(
                &[
                    (":message-type", "exception"),
                    (":exception-type", "validationException"),
                ],
                &unsupported,
            ),
        ),
    ] {
        let (base, server) = peer([
            validation,
            json_reply(converse_reply(
                "tool_use",
                json!([{"toolUse":{"toolUseId":"id","name":tool,"input":{}}}]),
            )),
        ])
        .await;
        let adapter = adapter(&base);
        let events = adapter
            .complete_stream(request(NOVA))
            .await
            .unwrap()
            .try_collect::<Vec<_>>()
            .await
            .unwrap();
        assert!(matches!(events.as_slice(), [
            Event::ToolCallSnapshot { id: Some(id), name: Some(name), arguments_json, authoritative: true, .. },
            Event::Completed { finish_reason: Some(CompletionFinishReason::ToolCalls), .. }
        ] if id == "id" && name == tool && arguments_json == "{}"));
        let [streaming, buffered] = exact_requests(server).await;
        assert_eq!(
            streaming.target,
            format!("POST /model/{NOVA}/converse-stream")
        );
        assert_eq!(buffered.target, format!("POST /model/{NOVA}/converse"));
        assert_eq!(streaming.json(), buffered.json());
    }
}

#[tokio::test]
async fn bedrock_binary_streams_validate_content_type_terminal_events_and_transport_errors() {
    let message_stop = frames([
        ("messageStart", json!({"role":"assistant"})),
        (
            "contentBlockDelta",
            json!({"contentBlockIndex":0,"delta":{"text":"partial"}}),
        ),
        ("messageStop", json!({"stopReason":"end_turn"})),
    ]);
    let mut interrupted = Reply::new("200 OK", EVENTSTREAM_CONTENT_TYPE, message_stop.clone());
    interrupted.content_length += 20;
    let (base, server) = peer([
        json_reply(json!({})),
        json_reply(json!({})),
        Reply::new("200 OK", EVENTSTREAM_CONTENT_TYPE, message_stop),
        interrupted,
    ])
    .await;
    let adapter = adapter(&base);
    for model in [NOVA, CLAUDE] {
        let error = match adapter.complete_stream(request(model)).await {
            Ok(_) => panic!("accepted a JSON response as a binary Bedrock stream"),
            Err(error) => error,
        };
        assert_eq!(error.provider_error_kind(), Some(Kind::MalformedResponse));
        assert!(error.to_string().contains("unexpected content type"));
    }
    let mut stream = adapter.complete_stream(request(NOVA)).await.unwrap();
    assert!(
        matches!(stream.next().await.unwrap().unwrap(), Event::TextDelta {delta, ..} if delta == "partial")
    );
    let error = stream.next().await.unwrap().unwrap_err();
    assert_eq!(error.provider_error_kind(), Some(Kind::MalformedResponse));
    assert!(error.retryable());
    assert!(error.to_string().contains("metadata"));
    assert!(stream.next().await.is_none());

    let stream = adapter.complete_stream(request(NOVA)).await.unwrap();
    let error = stream.try_collect::<Vec<_>>().await.unwrap_err();
    assert!(matches!(error, ProviderError::Http(..)));
    assert!(error.retryable());
    let [_, invoke, _, _] = exact_requests(server).await;
    assert_eq!(
        invoke.target,
        format!("POST /model/{CLAUDE}/invoke-with-response-stream")
    );
}

#[tokio::test]
async fn bedrock_control_plane_paginates_and_retains_profile_targets_and_streaming_capability() {
    let profile_id = "opaque-claude";
    let system_profile = format!("us.{NOVA}");
    let system_arn =
        format!("arn:aws:bedrock:us-west-2:123456789012:inference-profile/{system_profile}");
    let targets = json!([
        {"modelArn": FOUNDATION_ARN},
        {"modelArn": "arn:aws:bedrock:us-east-1::foundation-model/amazon.nova-micro-v1:0"}
    ]);
    let (base, server) = peer([
        json_reply(json!({"modelSummaries":[{
            "modelId":NOVA,"modelArn":FOUNDATION_ARN,"modelName":"Nova Micro",
            "responseStreamingSupported":false,"inputModalities":["TEXT","VIDEO"],"outputModalities":["TEXT"]
        }]})),
        json_reply(json!({"inferenceProfileSummaries":[{
            "inferenceProfileId":system_profile,"inferenceProfileArn":system_arn,
            "inferenceProfileName":"US Nova","type":"SYSTEM_DEFINED","models":targets
        }],"nextToken":"next/+?"})),
        json_reply(json!({"inferenceProfileSummaries":[{
            "inferenceProfileId":profile_id,"inferenceProfileArn":APPLICATION_PROFILE,
            "inferenceProfileName":"My profile","type":"APPLICATION","models":targets
        }]})),
        json_reply(converse_reply("stop_sequence", json!([{"text":"from profile"}]))),
    ]).await;
    let adapter = adapter(&base);
    let models = adapter.list_models().await.unwrap();
    assert_eq!(models.len(), 3);
    for profile in [&system_profile, profile_id] {
        let model = models
            .iter()
            .find(|model| model.id.as_ref() == profile)
            .unwrap();
        assert_eq!(model.catalog_model_id, Some(ModelId::new(NOVA)));
        assert_eq!(model.capabilities.streaming, CapabilitySupport::Unsupported);
    }
    for alias in [FOUNDATION_ARN, &system_arn, APPLICATION_PROFILE] {
        let caps = adapter.model_capabilities(&ModelId::new(alias));
        assert_eq!(caps.streaming, CapabilitySupport::Unsupported);
        assert_eq!(caps.video_input, CapabilitySupport::Supported);
    }
    let events = adapter
        .complete_stream(request(APPLICATION_PROFILE))
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    assert!(matches!(events.as_slice(), [
        Event::TextDelta { delta, .. }, Event::Completed {finish_reason: Some(CompletionFinishReason::Stop), ..}
    ] if delta == "from profile"));
    let [foundation, profiles, next, generation] = exact_requests(server).await;
    assert_eq!(foundation.target, "GET /foundation-models");
    assert_eq!(profiles.target, "GET /inference-profiles");
    assert_eq!(
        next.target,
        "GET /inference-profiles?nextToken=next%2F%2B%3F"
    );
    assert!(
        next.header("authorization")
            .contains("/us-west-2/bedrock/aws4_request")
    );
    assert!(generation.target.ends_with("/converse"));
    assert_eq!(
        generation.json()["messages"][0]["content"]
            .as_array()
            .unwrap()
            .last()
            .unwrap(),
        &json!({"cachePoint":{"type":"default"}})
    );
}

#[tokio::test]
async fn bedrock_discovery_rejects_repeated_tokens_and_invalid_gateway_responses() {
    let page = json!({"inferenceProfileSummaries":[],"nextToken":"same"});
    let (base, server) = peer([
        json_reply(json!({"modelSummaries":[]})),
        json_reply(page.clone()),
        json_reply(page),
    ])
    .await;
    let error = adapter(&base).list_models().await.unwrap_err();
    assert_eq!(error.provider_error_kind(), Some(Kind::MalformedResponse));
    assert!(error.to_string().contains("repeated nextToken"));
    let [_, _, repeated] = exact_requests(server).await;
    assert_eq!(repeated.target, "GET /inference-profiles?nextToken=same");

    let (base, server) = peer([
        json_reply(json!({"modelSummaries": []})),
        json_reply(json!({"data": [{"id": "gateway-model", "display_name": "Gateway Model"}]})),
    ])
    .await;
    let adapter = adapter(&format!("{base}/custom/v1/chat/completions"));
    let error = adapter.list_models().await.unwrap_err();
    assert_eq!(error.provider_error_kind(), Some(Kind::MalformedResponse));
    let models = adapter.list_models().await.unwrap();
    assert_eq!(models[0].id.as_ref(), "gateway-model");
    assert_eq!(models[0].display_name.as_deref(), Some("Gateway Model"));
    let [bad, good] = exact_requests(server).await;
    assert_eq!(bad.target, "GET /custom/v1/models");
    assert_eq!(good.target, bad.target);
}

#[tokio::test]
async fn bedrock_chat_sends_stop_and_top_p_in_both_modes() {
    let sse = concat!(
        "data: {\"choices\":[{\"delta\":{\"content\":\"streamed\"},\"finish_reason\":\"stop\"}]}\n\n",
        "data: [DONE]\n\n",
    );
    let (base, server) = peer([
        json_reply(json!({"choices":[{"message":{"role":"assistant","content":"buffered"},"finish_reason":"stop"}]})),
        Reply::new("200 OK", "text/event-stream", sse),
    ]).await;
    let adapter = adapter(&format!("{base}/openai/v1"));
    let mut request = request(NOVA);
    request.stop_sequences = vec!["done".into()];
    request.top_p = Some(0.5);
    let completion = adapter.complete(request.clone()).await.unwrap();
    assert_eq!(completion.text, "buffered");
    let events = adapter
        .complete_stream(request)
        .await
        .unwrap()
        .try_collect::<Vec<_>>()
        .await
        .unwrap();
    assert!(matches!(events.as_slice(), [
        Event::TextDelta {delta,..}, Event::Completed {finish_reason: Some(CompletionFinishReason::Stop), ..}
    ] if delta == "streamed"));
    let [buffered, streaming] = exact_requests(server).await;
    for captured in [&buffered, &streaming] {
        assert_eq!(captured.target, "POST /openai/v1/chat/completions");
        assert_eq!(captured.json()["model"], NOVA);
        assert_eq!(captured.json()["stop"], json!(["done"]));
        assert_eq!(captured.json()["top_p"], 0.5);
    }
    assert_eq!(streaming.json()["stream"], true);
    assert_eq!(
        streaming.json()["stream_options"],
        json!({"include_usage":true})
    );
    assert_ne!(buffered.json()["stream"], true);
}

#[tokio::test]
async fn bedrock_refreshes_chain_credentials_once_after_definitive_rejection() {
    for code in [
        "UnrecognizedClientException",
        "InvalidSignatureException",
        "InvalidClientTokenId",
        "ExpiredTokenException",
    ] {
        let rejected = Reply::new(
            "403 Forbidden",
            JSON_CONTENT_TYPE,
            json!({"__type": format!("com.amazonaws#{code}")}).to_string(),
        );
        let (base, server) = peer([rejected.clone(), rejected]).await;
        let mut adapter = test_adapter(&base, "us-west-2", None);
        let method = RotatingAws::inject(
            &mut adapter,
            credentials("old-key", "old-token"),
            credentials("replacement-key", "replacement-token"),
        );
        let error = adapter
            .send_request(
                "list_foundation_models",
                Method::GET,
                None,
                Vec::new(),
                |_| Ok(Url::parse(&format!("{base}/foundation-models")).unwrap()),
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.provider_error_kind(),
            Some(Kind::Authentication),
            "{code}"
        );
        assert!(!error.retryable(), "{code}");
        assert_eq!(*method.resolutions.lock().unwrap(), [false, true], "{code}");
        let [first, second] = exact_requests(server).await;
        assert!(
            first
                .header("authorization")
                .contains("Credential=old-key/")
        );
        assert!(
            second
                .header("authorization")
                .contains("Credential=replacement-key/")
        );
    }
}

#[tokio::test]
async fn bedrock_signs_hook_and_override_headers_once_per_attempt_after_refresh() {
    let expired = Reply::new("403 Forbidden", JSON_CONTENT_TYPE, "{}")
        .header("X-Amzn-Errortype", "ExpiredTokenException:aws");
    let (base, server) = peer([expired.clone(), expired]).await;
    let mut adapter = test_adapter(&base, "us-west-2", None);
    let method = RotatingAws::inject(
        &mut adapter,
        credentials("old-key", "old-token"),
        credentials("rotated-key", "rotated-token"),
    );
    let hook = Arc::new(HeaderHook::default());
    let body =
        crate::provider::utils::prepare_request_body_sync(&json!({"test":true}), &BTreeMap::new())
            .unwrap();
    let result = with_request_header_hook(
        hook.clone(),
        adapter.send_request(
            "test_sigv4",
            Method::POST,
            Some(&body),
            vec![
                ("content-type".into(), JSON_CONTENT_TYPE.into()),
                ("Content-Type".into(), "application/override".into()),
                ("HOST".into(), "fake.example".into()),
                ("Authorization".into(), "invalid".into()),
                ("X-Amz-Date".into(), "19990101T000000Z".into()),
                ("X-Amz-Security-Token".into(), "invalid".into()),
                ("X-Amz-Content-SHA256".into(), "invalid".into()),
            ],
            |_| Ok(Url::parse(&format!("{base}/model/{NOVA}/converse")).unwrap()),
        ),
    )
    .await;
    let error = result.unwrap_err();
    assert_eq!(error.provider_error_kind(), Some(Kind::Authentication));
    assert!(!error.retryable());
    assert_eq!(*method.resolutions.lock().unwrap(), [false, true]);
    assert_eq!(hook.calls.load(Ordering::Relaxed), 1);

    let url = format!("{base}/model/{NOVA}/converse");
    let [first, second] = exact_requests(server).await;
    for (record, key, token) in [
        (&first, "old-key", "old-token"),
        (&second, "rotated-key", "rotated-token"),
    ] {
        assert_eq!(record.header("content-type"), "application/hook");
        assert_eq!(record.header("x-bedrock-test-header"), "signed-hook");
        assert_eq!(record.header("x-amz-security-token"), token);
        assert_eq!(record.header("host"), base.trim_start_matches("http://"));
        assert!(!record.headers.contains_key("x-amz-content-sha256"));
        assert_eq!(record.body, body.bytes().as_ref());
        let time: SystemTime =
            chrono::NaiveDateTime::parse_from_str(record.header("x-amz-date"), "%Y%m%dT%H%M%SZ")
                .unwrap()
                .and_utc()
                .into();
        let expected = agena_provider_bedrock_signing::signed_headers_at(
            "POST",
            &url,
            &record.body,
            &[
                ("content-type".into(), "application/hook".into()),
                ("x-bedrock-test-header".into(), "signed-hook".into()),
                ("user-agent".into(), agena_domain::AGENA_USER_AGENT.into()),
            ],
            &credentials(key, token),
            "us-west-2",
            time,
        )
        .unwrap();
        assert_eq!(record.header("authorization"), expected["authorization"]);
    }
}

#[derive(Default)]
struct HeaderHook {
    calls: AtomicUsize,
}

impl ProviderRequestHeaderHook for HeaderHook {
    fn resolve(
        &self,
        provider_id: &str,
        mut headers: BTreeMap<String, String>,
        _: Option<CancellationToken>,
    ) -> Pin<Box<dyn Future<Output = Result<BTreeMap<String, String>, ProviderError>> + Send + '_>>
    {
        assert_eq!(provider_id, PROVIDER_ID);
        self.calls.fetch_add(1, Ordering::Relaxed);
        assert_eq!(headers.get("content-type").unwrap(), "application/override");
        for forbidden in [
            "host",
            "authorization",
            "x-amz-date",
            "x-amz-security-token",
            "x-amz-content-sha256",
        ] {
            assert!(!headers.contains_key(forbidden));
        }
        headers.insert("CONTENT-TYPE".into(), "application/hook".into());
        headers.insert("X-Bedrock-Test-Header".into(), "signed-hook".into());
        Box::pin(std::future::ready(Ok(headers)))
    }
}

#[tokio::test]
async fn bedrock_static_tokens_return_rotation_diagnostics() {
    let (base, server) = peer([Reply::new(
        "403 Forbidden",
        JSON_CONTENT_TYPE,
        r#"{"__type":"com.amazonaws#ExpiredTokenException","message":"redacted"}"#,
    )])
    .await;
    let error = adapter(&base).complete(request(NOVA)).await.unwrap_err();
    assert_eq!(error.provider_error_kind(), Some(Kind::Authentication));
    assert!(!error.retryable());
    assert!(error.to_string().contains("Rotate the configured AWS"));
    let [_] = exact_requests(server).await;
}

#[tokio::test]
async fn bedrock_aws_errors_classify_http_and_modeled_or_unmodeled_streams() {
    for (code, kind, retryable) in [
        ("ThrottlingException", Kind::RateLimited, true),
        ("ValidationException", Kind::InvalidRequest, false),
        ("ModelTimeoutException", Kind::Timeout, true),
        ("ServiceQuotaExceededException", Kind::QuotaExceeded, false),
        ("AccessDeniedException", Kind::Authentication, false),
        ("ModelNotReadyException", Kind::Unavailable, true),
        ("RequestTimeTooSkewed", Kind::Authentication, false),
        ("ServiceUnavailableException", Kind::Unavailable, true),
        ("InternalServerException", Kind::Unavailable, true),
    ] {
        let aws_type = format!("com.amazonaws.bedrock#{code}");
        let mut headers = HeaderMap::new();
        headers.insert("retry-after", "3".parse().unwrap());
        let raw = json!({"__type":aws_type,"Message":"test-upstream-detail"}).to_string();
        let (error, expired) = errors::http_error(StatusCode::BAD_REQUEST, &headers, &raw, true);
        assert!(!expired);
        assert_eq!(error.provider_error_kind(), Some(kind), "{code}");
        assert_eq!(error.retryable(), retryable, "{code}");
        assert_eq!(error.retry_after(), Some(Duration::from_secs(3)));
        assert!(!error.to_string().contains("test-upstream-detail"));
        if code == "RequestTimeTooSkewed" {
            assert!(error.to_string().contains("Synchronize the system clock"));
        }
        headers.insert(
            "x-amzn-errortype",
            format!("{code}:service").parse().unwrap(),
        );
        assert_eq!(
            errors::http_error(StatusCode::INTERNAL_SERVER_ERROR, &headers, "{}", false)
                .0
                .provider_error_kind(),
            Some(kind),
            "{code}"
        );

        let (base, server) = peer([
            Reply::new(
                "200 OK",
                EVENTSTREAM_CONTENT_TYPE,
                frame(
                    &[(":message-type", "exception"), (":exception-type", code)],
                    &json!({"message":"test-upstream-detail"}),
                ),
            ),
            Reply::new(
                "200 OK",
                EVENTSTREAM_CONTENT_TYPE,
                frame(
                    &[
                        (":message-type", "error"),
                        (":error-code", &aws_type),
                        (":error-message", "test-upstream-detail"),
                    ],
                    &Value::Null,
                ),
            ),
        ])
        .await;
        let adapter = adapter(&base);
        for model in [NOVA, CLAUDE] {
            let stream = adapter.complete_stream(request(model)).await.unwrap();
            let error = stream.try_collect::<Vec<_>>().await.unwrap_err();
            assert_eq!(error.provider_error_kind(), Some(kind), "{code}");
            assert_eq!(error.retryable(), retryable, "{code}");
            assert!(!error.to_string().contains("test-upstream-detail"));
        }
        let [_, _] = exact_requests(server).await;
    }
}

#[test]
fn bedrock_stop_reason_mapping_uses_the_service_reason() {
    for (raw, expected) in [
        ("end_turn", CompletionFinishReason::Stop),
        ("stop_sequence", CompletionFinishReason::Stop),
        ("tool_use", CompletionFinishReason::ToolCalls),
        ("max_tokens", CompletionFinishReason::Length),
        (
            "guardrail_intervened",
            CompletionFinishReason::ContentFilter,
        ),
        ("content_filtered", CompletionFinishReason::ContentFilter),
        (
            "model_context_window_exceeded",
            CompletionFinishReason::ContextWindowExceeded,
        ),
        ("refusal", CompletionFinishReason::Refusal),
        (
            "future_reason",
            CompletionFinishReason::Other("future_reason".into()),
        ),
    ] {
        assert_eq!(bedrock_finish_reason(Some(raw)), Some(expected), "{raw}");
    }
}

#[tokio::test]
async fn bedrock_anthropic_tool_loop_pins_stable_and_tail_cache_breakpoints() {
    let tool = ToolApiFunction::Call.function_name();
    let reply = json!({
        "id": "msg_cache",
        "model": CLAUDE,
        "stop_reason": "end_turn",
        "content": [{"type": "text", "text": "done"}],
        "usage": {"input_tokens": 10, "output_tokens": 5}
    });
    let build_loop_request = |rounds: usize| -> CompletionRequest {
        let mut messages = vec![json!({
            "role": "user",
            "parts": [{"type": "text", "text": "Start task"}]
        })];
        for round in 1..=rounds {
            let call_id = format!("call_{round}");
            messages.push(json!({
                "role": "assistant",
                "parts": [{
                    "type": "tool_call",
                    "id": call_id,
                    "function": tool,
                    "arguments_json": format!(r#"{{"round":{round}}}"#)
                }]
            }));
            messages.push(json!({
                "role": "tool",
                "parts": [{
                    "type": "tool_result",
                    "tool_call_id": call_id,
                    "function": tool,
                    "status": "completed",
                    "output_json": r#"{"ok":true}"#
                }]
            }));
        }
        serde_json::from_value(json!({
            "model": CLAUDE,
            "system": "System prompt",
            "messages": messages,
            "tools": [{
                "name": tool,
                "description": "Call a tool",
                "input_schema": {"type": "object"},
                "output_schema": {}
            }]
        }))
        .unwrap()
    };

    let (base, server) = peer([json_reply(reply.clone()), json_reply(reply)]).await;
    let adapter = adapter(&base);
    adapter.complete(build_loop_request(3)).await.unwrap();
    adapter.complete(build_loop_request(12)).await.unwrap();

    let [short_req, long_req] = exact_requests(server).await;
    let collect_breakpoints = |body: &Value| -> (usize, Vec<(usize, usize)>) {
        let tool_count = body["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item.get("cache_control").is_some())
            .count();
        let system_count = body["system"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|item| item.get("cache_control").is_some())
            .count();
        let message_marks: Vec<(usize, usize)> = body["messages"]
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .flat_map(|(msg_idx, msg)| {
                msg["content"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .enumerate()
                    .filter_map(move |(blk_idx, block)| {
                        block.get("cache_control").map(|_| (msg_idx, blk_idx))
                    })
            })
            .collect();
        (
            tool_count + system_count + message_marks.len(),
            message_marks,
        )
    };

    // Short loop (3 rounds -> 7 messages): tools + system + user anchor (0, 0) + tail tool_result (6, 0).
    let short_body = short_req.json();
    let (short_total, short_marks) = collect_breakpoints(&short_body);
    assert_eq!(short_total, 4);
    assert_eq!(
        short_body["tools"][0]["cache_control"],
        json!({"type": "ephemeral"})
    );
    assert_eq!(
        short_body["system"][0]["cache_control"],
        json!({"type": "ephemeral"})
    );
    assert_eq!(short_marks, vec![(0, 0), (6, 0)]);
    assert_eq!(
        short_body["messages"][6]["content"][0]["type"],
        "tool_result"
    );

    // Long loop (12 rounds -> 25 messages, tail pos 25): user pos 1 falls outside
    // the 20-block lookback, so stable pins at stride-16 pos 16 (msg 15) + tail tool_result (24, 0).
    let long_body = long_req.json();
    let (long_total, long_marks) = collect_breakpoints(&long_body);
    assert_eq!(long_total, 4);
    assert_eq!(long_marks, vec![(15, 0), (24, 0)]);
    assert_eq!(
        long_body["messages"][24]["content"][0]["type"],
        "tool_result"
    );
}

#[tokio::test]
async fn bedrock_converse_claude_tool_loop_adds_trailing_cache_point_on_tool_result() {
    let tool = ToolApiFunction::Call.function_name();
    let claude_foundation_arn =
        "arn:aws:bedrock:us-west-2::foundation-model/anthropic.claude-sonnet-4-5-20250929-v1:0";
    let (base, server) = peer([
        json_reply(json!({"modelSummaries": []})),
        json_reply(json!({"inferenceProfileSummaries": [{
            "inferenceProfileId": "opaque-claude",
            "inferenceProfileArn": APPLICATION_PROFILE,
            "inferenceProfileName": "Opaque Claude",
            "type": "APPLICATION",
            "models": [{"modelArn": claude_foundation_arn}]
        }]})),
        json_reply(converse_reply("end_turn", json!([{"text": "claude ok"}]))),
        json_reply(converse_reply("end_turn", json!([{"text": "nova ok"}]))),
    ])
    .await;
    let adapter = adapter(&base);
    adapter.list_models().await.unwrap();

    let build_tool_loop_request = |model: &str| -> CompletionRequest {
        serde_json::from_value(json!({
            "model": model,
            "system": "System prompt",
            "messages": [
                {"role": "user", "parts": [{"type": "text", "text": "Start task"}]},
                {"role": "assistant", "parts": [{
                    "type": "tool_call",
                    "id": "call-1",
                    "function": tool,
                    "arguments_json": r#"{"a":1}"#
                }]},
                {"role": "tool", "parts": [{
                    "type": "tool_result",
                    "tool_call_id": "call-1",
                    "function": tool,
                    "status": "completed",
                    "output_json": r#"{"ok":true}"#
                }]}
            ],
            "tools": [{
                "name": tool,
                "description": "Call a tool",
                "input_schema": {"type": "object"},
                "output_schema": {}
            }]
        }))
        .unwrap()
    };

    adapter
        .complete(build_tool_loop_request(APPLICATION_PROFILE))
        .await
        .unwrap();
    adapter
        .complete(build_tool_loop_request(NOVA))
        .await
        .unwrap();

    let [_, _, claude_req, nova_req] = exact_requests(server).await;

    // Claude Converse places 4 cachePoints: system, toolConfig, stable user message, and trailing toolResult.
    let claude_body = claude_req.json();
    assert_eq!(
        claude_body["system"],
        json!([
            {"text": "System prompt"},
            {"cachePoint": {"type": "default"}}
        ])
    );
    assert_eq!(
        claude_body["toolConfig"]["tools"]
            .as_array()
            .unwrap()
            .last()
            .unwrap(),
        &json!({"cachePoint": {"type": "default"}})
    );
    assert_eq!(
        claude_body["messages"][0]["content"]
            .as_array()
            .unwrap()
            .last()
            .unwrap(),
        &json!({"cachePoint": {"type": "default"}})
    );
    assert!(
        claude_body["messages"][1]["content"]
            .as_array()
            .unwrap()
            .iter()
            .all(|block| block.get("cachePoint").is_none())
    );
    assert_eq!(
        claude_body["messages"][2]["content"]
            .as_array()
            .unwrap()
            .last()
            .unwrap(),
        &json!({"cachePoint": {"type": "default"}})
    );

    // Nova Converse remains unchanged: system + last text/media user message only (no toolConfig or trailing toolResult cachePoint).
    let nova_body = nova_req.json();
    assert_eq!(
        nova_body["system"],
        json!([
            {"text": "System prompt"},
            {"cachePoint": {"type": "default"}}
        ])
    );
    assert!(
        nova_body["toolConfig"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry.get("cachePoint").is_none())
    );
    assert_eq!(
        nova_body["messages"][0]["content"]
            .as_array()
            .unwrap()
            .last()
            .unwrap(),
        &json!({"cachePoint": {"type": "default"}})
    );
    assert!(
        nova_body["messages"][2]["content"]
            .as_array()
            .unwrap()
            .iter()
            .all(|block| block.get("cachePoint").is_none())
    );
}

fn converse_reply(stop_reason: &str, content: Value) -> Value {
    json!({
        "output":{"message":{"role":"assistant","content":content}},
        "stopReason":stop_reason,
        "usage":{"inputTokens":1,"outputTokens":1,"totalTokens":2},
        "metrics":{"latencyMs":1}
    })
}

#[derive(Clone)]
struct Reply {
    status: &'static str,
    content_type: &'static str,
    headers: Vec<(&'static str, &'static str)>,
    body: Vec<u8>,
    content_length: usize,
}

impl Reply {
    fn new(status: &'static str, content_type: &'static str, body: impl Into<Vec<u8>>) -> Self {
        let body = body.into();
        Self {
            status,
            content_type,
            headers: Vec::new(),
            content_length: body.len(),
            body,
        }
    }

    fn header(mut self, key: &'static str, value: &'static str) -> Self {
        self.headers.push((key, value));
        self
    }
}

fn json_reply(value: Value) -> Reply {
    Reply::new("200 OK", JSON_CONTENT_TYPE, value.to_string())
}

struct RecordedRequest {
    target: String,
    headers: BTreeMap<String, Vec<String>>,
    body: Vec<u8>,
}

impl RecordedRequest {
    fn header(&self, name: &str) -> &str {
        let [value] = self.headers[name].as_slice() else {
            panic!("{name} appeared more than once on the wire");
        };
        value
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }
}

// Exercise the adapter's actual HTTP request and Smithy response boundaries.
async fn peer<const N: usize>(replies: [Reply; N]) -> (String, JoinHandle<Vec<RecordedRequest>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let mut requests = Vec::new();
        for reply in replies {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut received = Vec::new();
            let mut buffer = [0; 4096];
            let boundary = loop {
                let read = socket.read(&mut buffer).await.unwrap();
                assert_ne!(read, 0, "peer closed before sending request headers");
                received.extend_from_slice(&buffer[..read]);
                if let Some(index) = received.windows(4).position(|bytes| bytes == b"\r\n\r\n") {
                    break index;
                }
            };
            let head = std::str::from_utf8(&received[..boundary]).unwrap();
            let mut lines = head.lines();
            let target = lines
                .next()
                .unwrap()
                .strip_suffix(" HTTP/1.1")
                .unwrap()
                .to_owned();
            let mut headers = BTreeMap::<String, Vec<String>>::new();
            for line in lines {
                let (name, value) = line.split_once(':').unwrap();
                headers
                    .entry(name.to_ascii_lowercase())
                    .or_default()
                    .push(value.trim().to_owned());
            }
            let size = headers
                .get("content-length")
                .map_or(0, |values| values[0].parse::<usize>().unwrap());
            let mut body = received.split_off(boundary + 4);
            let rest = body.len();
            body.resize(size, 0);
            socket.read_exact(&mut body[rest..]).await.unwrap();
            requests.push(RecordedRequest {
                target,
                headers,
                body,
            });
            let mut response = format!(
                "HTTP/1.1 {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n",
                reply.status, reply.content_type, reply.content_length,
            );
            for (name, value) in reply.headers {
                response.push_str(&format!("{name}: {value}\r\n"));
            }
            response.push_str("\r\n");
            socket.write_all(response.as_bytes()).await.unwrap();
            socket.write_all(&reply.body).await.unwrap();
        }
        requests
    });
    (base, server)
}

async fn exact_requests<const N: usize>(
    server: JoinHandle<Vec<RecordedRequest>>,
) -> [RecordedRequest; N] {
    tokio::time::timeout(Duration::from_secs(5), server)
        .await
        .expect("the Bedrock fixture saw every expected request")
        .unwrap()
        .try_into()
        .unwrap_or_else(|requests: Vec<_>| panic!("expected {N} requests, got {}", requests.len()))
}

fn frames<const N: usize>(events: [(&str, Value); N]) -> Vec<u8> {
    events
        .into_iter()
        .flat_map(|(kind, value)| {
            frame(
                &[
                    (":message-type", "event"),
                    (":event-type", kind),
                    (":content-type", JSON_CONTENT_TYPE),
                ],
                &value,
            )
        })
        .collect()
}

fn frame(headers: &[(&str, &str)], value: &Value) -> Vec<u8> {
    let mut encoded = Vec::new();
    for (name, value) in headers {
        encoded.push(u8::try_from(name.len()).unwrap());
        encoded.extend_from_slice(name.as_bytes());
        encoded.push(7);
        encoded.extend_from_slice(&u16::try_from(value.len()).unwrap().to_be_bytes());
        encoded.extend_from_slice(value.as_bytes());
    }
    let payload = value.to_string();
    let mut frame = Vec::new();
    frame.extend_from_slice(
        &u32::try_from(encoded.len() + payload.len() + 16)
            .unwrap()
            .to_be_bytes(),
    );
    frame.extend_from_slice(&u32::try_from(encoded.len()).unwrap().to_be_bytes());
    frame.extend_from_slice(&crc32(&frame).to_be_bytes());
    frame.extend_from_slice(&encoded);
    frame.extend_from_slice(payload.as_bytes());
    frame.extend_from_slice(&crc32(&frame).to_be_bytes());
    frame
}

fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0, |mut crc, &byte| {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ if crc & 1 == 1 { 0xEDB8_8320 } else { 0 };
        }
        crc
    })
}
