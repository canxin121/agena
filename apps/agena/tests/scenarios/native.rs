//! Native model protocol end-to-end tests use the *same strict script engine*
//! but send different HTTP wire formats to actual provider adapters.

use super::fixture;
use agena_testkit::{ModelEvent, ModelProtocol, NativeProtocol, Reply, RequestMatch, TestResult};
use anyhow::ensure;
use serde_json::json;

async fn native_text(protocol: NativeProtocol) -> TestResult {
    fixture()
        .native_protocol(protocol)
        .run(move |case| async move {
            let path = protocol.request_path().to_owned();
            let model = case
                .model()
                .expect(RequestMatch::new(
                    format!("native {protocol:?} wire request"),
                    move |request| {
                        request.method == "POST"
                            && request.path == path
                            && request.body.to_string().contains("native-adapter-question")
                            && (protocol != NativeProtocol::Gemini
                                || request.query_values("alt") == ["sse"])
                    },
                ))
                .reply(protocol.text("native-protocol-answered"));
            let user = case.user().new_session().await?;
            let result = user
                .send("native-adapter-question")
                .await?
                .wait_settled()
                .await?;
            result.assert_succeeded()?;
            result.assert_assistant_text("native-protocol-answered")?;
            let request = model.observed().await?;
            ensure!(request.path == protocol.request_path());
            ensure!(request.body.to_string().contains("native-adapter-question"));
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_messages_is_a_real_native_provider_stream() -> TestResult {
    native_text(NativeProtocol::Anthropic).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gemini_generate_content_is_a_real_native_provider_stream() -> TestResult {
    native_text(NativeProtocol::Gemini).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ollama_chat_is_a_real_native_provider_json_line_stream() -> TestResult {
    native_text(NativeProtocol::Ollama).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_chat_completions_uses_its_own_native_sse_protocol() -> TestResult {
    native_text(NativeProtocol::OpenAiChat).await
}

async fn native_tool(protocol: NativeProtocol) -> TestResult {
    fixture()
        .native_protocol(protocol)
        .seed_file("workspace/native.txt", b"actual-native-tool-bytes".to_vec())
        .run(move |case| async move {
            let route = protocol.request_path().to_owned();
            let initial = case
                .model()
                .expect(RequestMatch::new(
                    "native provider declares the original user request",
                    move |request| {
                        request.method == "POST"
                            && request.path == route
                            && request.body.to_string().contains("native-tool-file-read")
                    },
                ))
                .reply(protocol.tool(
                    "native-call-1",
                    "fs.read",
                    json!({"file_path":"native.txt"}),
                ));
            let route = protocol.request_path().to_owned();
            case.model()
                .expect(RequestMatch::new(
                    "native provider receives the true tool output",
                    move |request| {
                        request.path == route
                            && request
                                .body
                                .to_string()
                                .contains("actual-native-tool-bytes")
                            && (protocol != NativeProtocol::Ollama
                                || request.body["messages"].as_array().is_some_and(|messages| {
                                    messages.iter().any(|item| {
                                        item["role"] == "assistant"
                                            && item["tool_calls"][0]["function"]["name"] == "tools_call"
                                            && item["tool_calls"][0]["function"]["arguments"]["tool"] == "fs.read"
                                    }) && messages.iter().any(|item| {
                                        item["role"] == "tool"
                                            && item["content"].as_str().is_some_and(|s| s.contains("actual-native-tool-bytes"))
                                    })
                                }))
                    },
                ))
                .after(&initial)
                .reply(protocol.text("native-tool-verified"));

            let user = case.user().new_session().await?;
            let run = user.send("native-tool-file-read").await?;
            let result = run.wait_settled().await?;
            result.assert_succeeded()?;
            result.assert_assistant_text("native-tool-verified")?;
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_native_tool_calls_execute_real_filesystem() -> TestResult {
    native_tool(NativeProtocol::Anthropic).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gemini_native_tool_calls_execute_real_filesystem() -> TestResult {
    native_tool(NativeProtocol::Gemini).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ollama_native_tool_calls_execute_real_filesystem() -> TestResult {
    native_tool(NativeProtocol::Ollama).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn openai_chat_native_tool_calls_execute_real_filesystem() -> TestResult {
    native_tool(NativeProtocol::OpenAiChat).await
}

/// A native adapter must propagate a real provider rejection; the local
/// server must never manufacture a normal assistant reply in this case.
async fn native_provider_rejects(protocol: NativeProtocol) -> TestResult {
    fixture().native_protocol(protocol).run(move |case| async move {
        let path = protocol.request_path().to_owned();
        let rejected = case.model().expect(RequestMatch::new(
            format!("native {protocol:?} deliberately returns HTTP 400"),
            move |request| request.path == path && request.body.to_string().contains("native-provider-rejection"),
        )).reply(agena_testkit::Reply::raw_json(400, json!({
            "error":{"message":"native fixture rejects this request","type":"invalid_request_error"}
        })));
        let user = case.user().new_session().await?;
        let result = user.send("native-provider-rejection").await?.wait_settled().await?;
        result.assert_failed()?;
        rejected.finished().await?;
        Ok(())
    }).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_anthropic_provider_errors_are_real_http_failures() -> TestResult {
    native_provider_rejects(NativeProtocol::Anthropic).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_gemini_provider_errors_are_real_http_failures() -> TestResult {
    native_provider_rejects(NativeProtocol::Gemini).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_ollama_provider_errors_are_real_http_failures() -> TestResult {
    native_provider_rejects(NativeProtocol::Ollama).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_openai_chat_provider_errors_are_real_http_failures() -> TestResult {
    native_provider_rejects(NativeProtocol::OpenAiChat).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bedrock_anthropic_uses_signed_invoke_and_binary_eventstream() -> TestResult {
    native_text(NativeProtocol::BedrockAnthropic).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bedrock_anthropic_native_tools_execute_real_filesystem() -> TestResult {
    native_tool(NativeProtocol::BedrockAnthropic).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bedrock_anthropic_provider_http_errors_are_real_failures() -> TestResult {
    native_provider_rejects(NativeProtocol::BedrockAnthropic).await
}

/// The same request matchers, thinking/text builders, two parallel tool calls,
/// byte fragmentation, and strict tool-result checks traverse each real parser.
async fn uniform_native_round_trip(protocol: agena_testkit::ModelProtocol) -> TestResult {
    use agena_testkit::Usage;
    fixture()
        .model_protocol(protocol)
        .seed_file("workspace/native-a.txt", b"first-native-evidence".to_vec())
        .seed_file("workspace/native-b.txt", b"second-native-evidence".to_vec())
        .run(move |case| async move {
            let first = case
                .model()
                .expect(
                    RequestMatch::user_text("uniform-native-round-trip")
                        .protocol(protocol)
                        .streaming(true)
                        .declares_function("tools_call"),
                )
                .reply(
                    Reply::text_chunks(["原生", "回答"])
                        .with_thinking_chunks(["inspect ", "both files"])
                        .with_tool_call("native-a", "fs.read", json!({"file_path":"native-a.txt"}))
                        .with_tool_call("native-b", "fs.read", json!({"file_path":"native-b.txt"}))
                        .usage(Usage::tokens(17, 11).cached(4).reasoning(3))
                        .fragment_bytes(7),
                );
            let second = case
                .model()
                .expect(
                    RequestMatch::tool_output("native-a")
                        .and_named("second correlated tool output", |request| {
                            request.tool_output("native-b").is_some()
                        })
                        .protocol(protocol),
                )
                .after(&first)
                .check_tool_output_contains("native-a", "first-native-evidence")
                .check_tool_output_contains("native-b", "second-native-evidence")
                .reply(Reply::text_chunks(["完成", "验证"]).fragment_bytes(5));
            let user = case.user().new_session().await?;
            let result = user
                .send("uniform-native-round-trip")
                .await?
                .wait_settled()
                .await?;
            result.assert_succeeded()?;
            result.assert_text_contains("原生回答")?;
            result.assert_text_contains("完成验证")?;
            let request = first.observed().await?;
            ensure!(request.protocol() == Some(protocol));
            ensure!(request.decoded_model().as_deref() == Some(protocol.model_id()));
            if protocol == agena_testkit::ModelProtocol::BedrockAnthropic {
                ensure!(
                    request
                        .header("authorization")
                        .is_some_and(|value| value.starts_with("AWS4-HMAC-SHA256 "))
                );
                ensure!(request.header("x-amz-date").is_some());
                ensure!(
                    request.body.get("model").is_none(),
                    "Bedrock native model is in the path"
                );
            }
            second.finished().await?;
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_uniform_api_keeps_thinking_parallel_tools_and_utf8_fragments() -> TestResult {
    uniform_native_round_trip(agena_testkit::ModelProtocol::Anthropic).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gemini_uniform_api_keeps_thinking_parallel_tools_and_utf8_fragments() -> TestResult {
    uniform_native_round_trip(agena_testkit::ModelProtocol::Gemini).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bedrock_uniform_api_keeps_thinking_parallel_tools_and_utf8_fragments() -> TestResult {
    uniform_native_round_trip(agena_testkit::ModelProtocol::BedrockAnthropic).await
}

async fn anthropic_metadata_only_checkpoint(pause: bool) -> TestResult {
    let protocol = ModelProtocol::Anthropic;
    let stop_reason = if pause { "pause_turn" } else { "end_turn" };
    let follow_up = if pause {
        "create checkpoint"
    } else {
        "use checkpoint"
    };
    let block = json!({"type":"compaction","encrypted_content":"opaque-checkpoint"});
    fixture()
        .model_protocol(protocol)
        .configure_global(|config| {
            config["providers"]["testkit"]["adapters"]["anthropic"]["extra_beta_header"] =
                json!("compact-2026-01-12");
        })
        .run(move |case| async move {
            let checkpoint = case
                .model()
                .expect(RequestMatch::user_text("create checkpoint").protocol(protocol))
                .reply(protocol.events([
                    ModelEvent::json(json!({"type":"message_start","message":{
                        "id":"checkpoint-only","type":"message","role":"assistant",
                        "model":protocol.model_id(),"content":[],"stop_reason":null,
                        "usage":{"input_tokens":5,"output_tokens":0}
                    }})),
                    ModelEvent::json(json!({"type":"content_block_start","index":0,
                        "content_block":block})),
                    ModelEvent::json(json!({"type":"content_block_stop","index":0})),
                    ModelEvent::json(json!({"type":"message_delta",
                        "delta":{"stop_reason":stop_reason},"usage":{"output_tokens":1}})),
                    ModelEvent::json(json!({"type":"message_stop"})),
                ]));
            let resumed = case
                .model()
                .expect(RequestMatch::user_text(follow_up).protocol(protocol))
                .after(&checkpoint)
                .reply(Reply::text("checkpoint-replayed"));
            let user = case.user().new_session().await?;
            let first = user.send("create checkpoint").await?.wait_settled().await?;
            first.assert_succeeded()?;
            let result = if pause {
                first
            } else {
                first.assert_assistant_text("")?;
                user.send(follow_up).await?.wait_settled().await?
            };
            result.assert_succeeded()?;
            result.assert_assistant_text("checkpoint-replayed")?;
            let request = resumed.observed().await?;
            ensure!(request.body["messages"].as_array().is_some_and(|messages| {
                messages.iter().any(|message| {
                    message["role"] == "assistant"
                        && message["content"].as_array().is_some_and(|content| {
                            content.len() == 1
                                && content[0]["type"] == "compaction"
                                && content[0]["encrypted_content"] == block["encrypted_content"]
                        })
                })
            }));
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_checkpoint_only_round_succeeds_and_replays_on_next_user_turn() -> TestResult {
    anthropic_metadata_only_checkpoint(false).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn anthropic_checkpoint_only_pause_continues_with_the_saved_block() -> TestResult {
    anthropic_metadata_only_checkpoint(true).await
}

async fn gitlab_transports_with_custom_instance(instance_on_auth: bool) -> TestResult {
    use agena_api::management::provider::{AuthMethodId, CredentialSummary};
    use agena_api::resource::{ModelRef, RunOptions};
    use agena_runtime::provider::auth::CredentialVault;
    use agena_testkit::{ModelOptions, ModelRoute, SettingsLayer};
    use axum::{
        Form, Json, Router,
        http::{HeaderMap, StatusCode},
        routing::post,
    };
    use std::{collections::HashMap, time::Duration};

    const EXPIRED_ACCESS: &str = "expired-instance-token";
    const ORIGINAL_REFRESH: &str = "fixture-refresh";
    const FRESH_ACCESS: &str = "fresh-instance-token";
    const ROTATED_REFRESH: &str = "rotated-instance-refresh";
    let routes = [
        (
            "openai_responses",
            "enterprise-codex-responses",
            ModelProtocol::OpenAiResponses,
            "/ai/v1/proxy/openai/v1/responses",
        ),
        (
            "openai_chat_completions",
            "enterprise-codex-chat",
            ModelProtocol::OpenAiChat,
            "/ai/v1/proxy/openai/v1/chat/completions",
        ),
        (
            "anthropic",
            "enterprise-messages",
            ModelProtocol::Anthropic,
            "/ai/v1/proxy/anthropic/v1/messages",
        ),
        (
            "gitlab",
            "enterprise-direct",
            ModelProtocol::OpenAiChat,
            "/ai/v1/proxy/openai/v1/chat/completions",
        ),
    ];
    fixture()
        .model_options(ModelOptions {
            routes: routes
                .iter()
                .filter(|(adapter, _, _, _)| *adapter != "gitlab")
                .map(|(_, _, protocol, path)| ModelRoute::post(*path).for_protocol(*protocol))
                .collect(),
            default_timeout: Duration::from_secs(20),
            ..Default::default()
        })
        .env("GITLAB_CLIENT_ID", "fixture-client")
        .env_remove("GITLAB_CLIENT_SECRET")
        .before_start(move |case| async move {
            let refresh = post(|Form(form): Form<HashMap<String, String>>| async move {
                if form.get("grant_type").map(String::as_str) != Some("refresh_token")
                    || form.get("refresh_token").map(String::as_str) != Some(ORIGINAL_REFRESH)
                {
                    return Err(StatusCode::BAD_REQUEST);
                }
                Ok(Json(json!({
                    "token_type": "Bearer",
                    "access_token": FRESH_ACCESS,
                    "refresh_token": ROTATED_REFRESH,
                    "expires_in": 3600
                })))
            });
            let direct_access = post(|headers: HeaderMap| async move {
                if headers
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    .and_then(|value| value.strip_prefix("Bearer "))
                    != Some(FRESH_ACCESS)
                {
                    return Err(StatusCode::UNAUTHORIZED);
                }
                Ok(Json(json!({"token": "gateway-token", "expires_in": 1800})))
            });
            let peer = case
                .serve_http(
                    Router::new()
                        .route("/self-managed/oauth/token", refresh)
                        .route(
                            "/self-managed/api/v4/ai/third_party_agents/direct_access",
                            direct_access,
                        ),
                )
                .await?;
            let instance = peer.url("self-managed");
            let method = AuthMethodId::builtin_gitlab_duo();
            let vault = CredentialVault::at_secrets_dir(case.data_dir().join("secrets"));
            // An expired OAuth credential makes the real Duo adapter refresh before Direct Access.
            let credential = vault.create_active(
                method.clone(),
                None,
                CredentialSummary {
                    kind_label: "GitLab OAuth".into(),
                    account_label: None,
                    account_id: Some("fixture-account".into()),
                    enterprise_host: Some("127.0.0.1".into()),
                    expires_at_ms: Some(1),
                    detail: None,
                },
                "fixture-principal".into(),
                json!({
                    "kind": "oauth", "enterprise_url": instance, "expires_at_ms": 1,
                    "access_token": EXPIRED_ACCESS, "refresh_token": ORIGINAL_REFRESH,
                    "account_id": "fixture-account"
                }),
            )?;
            let model = case.model();
            let gateway = model.base_url().trim_end_matches("/v1");
            let mut config: serde_json::Value =
                serde_json::from_slice(&tokio::fs::read(&case.paths().global_config).await?)?;
            let provider = &mut config["providers"]["testkit"];
            provider["endpoint"] = json!({"base_url": peer.url("/unused")});
            provider["adapters"] = json!({});
            for (id, model, _, _) in routes {
                provider["adapters"][id] = json!({
                    "enabled":true,
                    "model_discovery":"configured_only",
                    "models":{(model):{"native_compaction":false,"context_window_tokens":131072}}
                });
            }
            provider["auth"] = json!({
                "method": method, "credential_id": credential.id,
                "config": {"ai_gateway_url": gateway}
            });
            if instance_on_auth {
                provider["auth"]["config"]["instance_url"] = json!(instance);
            } else {
                provider["adapters"]["gitlab"]["instance_url"] = json!(instance);
            }
            config["providers"]["default_selection"]["model"] = json!(routes[0].1);
            case.write_config(SettingsLayer::Global, config).await
        })
        .run(move |case| async move {
            for (adapter, model, protocol, path) in routes {
                let user = case.user().new_session().await?;
                let reply = case
                    .model()
                    .expect(
                        RequestMatch::user_text(adapter)
                            .protocol(protocol)
                            .model(model),
                    )
                    .reply(Reply::text("routed through GitLab"));
                let options = RunOptions {
                    model: Some(ModelRef::new_with_adapter("testkit", adapter, model)),
                    ..Default::default()
                };
                let result = user
                    .send_with(adapter, options)
                    .await?
                    .wait_settled()
                    .await?;
                result.assert_succeeded()?;
                result.assert_assistant_text("routed through GitLab")?;
                let request = reply.observed().await?;
                ensure!(request.path == path);
                ensure!(request.header("authorization") == Some("Bearer gateway-token"));
            }
            let config = tokio::fs::read_to_string(&case.paths().global_config).await?;
            for secret in [
                EXPIRED_ACCESS,
                ORIGINAL_REFRESH,
                FRESH_ACCESS,
                ROTATED_REFRESH,
            ] {
                ensure!(
                    !config.contains(secret),
                    "GitLab OAuth secret appeared in agena.json"
                );
            }
            let vault = CredentialVault::at_secrets_dir(case.data_dir().join("secrets"));
            let credentials = vault.list_metadata()?;
            let [credential] = credentials.as_slice() else {
                anyhow::bail!("expected one GitLab Vault credential: {credentials:?}");
            };
            ensure!(
                credential.version == 2,
                "expected exactly one GitLab OAuth refresh"
            );
            let rotated = vault
                .get(&credential.id)?
                .ok_or_else(|| anyhow::anyhow!("GitLab credential disappeared"))?;
            assert_eq!(rotated.payload["access_token"], FRESH_ACCESS);
            assert_eq!(rotated.payload["refresh_token"], ROTATED_REFRESH);
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gitlab_explicit_transports_use_the_provider_auth_instance() -> TestResult {
    gitlab_transports_with_custom_instance(true).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn gitlab_explicit_transports_inherit_the_direct_adapter_instance() -> TestResult {
    gitlab_transports_with_custom_instance(false).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bedrock_binary_service_exception_fails_the_actual_run() -> TestResult {
    fixture()
        .model_protocol(ModelProtocol::BedrockAnthropic)
        .run(|case| async move {
            let failure = case
                .model()
                .expect(RequestMatch::user_text("native-binary-error"))
                .reply(
                    ModelProtocol::BedrockAnthropic
                        .events([ModelEvent::exception(
                            "validationException",
                            json!({"message":"fixture-native-validation-error"}),
                        )])
                        .fragment_bytes(3),
                );
            let user = case.user().new_session().await?;
            let result = user
                .send("native-binary-error")
                .await?
                .wait_settled()
                .await?;
            result.assert_failed()?;
            failure.finished().await?;
            Ok(())
        })
        .await
}

/// A clean HTTP EOF is not an application-level completion. In particular,
/// the adapter must not turn partially streamed text into a successful turn.
async fn incomplete_native_stream_fails(protocol: agena_testkit::ModelProtocol) -> TestResult {
    let events = match protocol {
        agena_testkit::ModelProtocol::Anthropic
        | agena_testkit::ModelProtocol::BedrockAnthropic => vec![
            ModelEvent::json(json!({
                "type":"message_start",
                "message":{"id":"incomplete-response", "type":"message", "role":"assistant",
                    "model":protocol.model_id(), "content":[], "stop_reason":null,
                    "stop_sequence":null,"usage":{"input_tokens":5,"output_tokens":0}}
            })),
            ModelEvent::json(json!({"type":"content_block_start", "index":0,
                "content_block":{"type":"text","text":""}})),
            ModelEvent::json(json!({"type":"content_block_delta", "index":0,
                "delta":{"type":"text_delta","text":"unconfirmed-prefix"}})),
        ],
        agena_testkit::ModelProtocol::Gemini => vec![ModelEvent::json(json!({
            "modelVersion":"fake-model", "candidates":[{"index":0,
                "content":{"role":"model","parts":[{"text":"unconfirmed-prefix"}]}}]
        }))],
        agena_testkit::ModelProtocol::Ollama => vec![ModelEvent::json(json!({
            "model":"fake-model","created_at":"1970-01-01T00:00:00Z",
            "message":{"role":"assistant","content":"unconfirmed-prefix"}, "done":false
        }))],
        _ => unreachable!("only missing-terminal native streams use this fixture"),
    };
    fixture()
        .model_protocol(protocol)
        .run(move |case| async move {
            let model = case.model();
            let request = RequestMatch::user_text("native-missing-terminal").protocol(protocol);
            let mut step = model
                .expect(request.clone())
                .reply(protocol.events(events.clone()));
            if protocol != ModelProtocol::Gemini {
                // These adapters retry up to five times while verifying the streamed prefix.
                for _ in 0..5 {
                    step = model
                        .expect(request.clone())
                        .after(&step)
                        .reply(protocol.events(events.clone()));
                }
            }
            let user = case.user().new_session().await?;
            let run = user.send("native-missing-terminal").await?;
            let result = run.wait_settled().await?;
            step.finished().await?;
            result.assert_failed()?;
            result.assert_assistant_text("unconfirmed-prefix")?;
            ensure!(
                result.parts.iter().any(|part| part.kind == "error"
                    && part.content["problem"]["code"] == "provider.invalid_response"
                    && part.content["problem"]["category"] == "protocol_failure"),
                "{protocol:?} did not report the missing terminal as a provider protocol failure: {:?}",
                result.parts
            );
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_anthropic_clean_eof_without_message_stop_fails() -> TestResult {
    incomplete_native_stream_fails(agena_testkit::ModelProtocol::Anthropic).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_bedrock_clean_eof_without_message_stop_fails() -> TestResult {
    incomplete_native_stream_fails(agena_testkit::ModelProtocol::BedrockAnthropic).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_gemini_clean_eof_without_finish_reason_fails() -> TestResult {
    incomplete_native_stream_fails(agena_testkit::ModelProtocol::Gemini).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn native_ollama_clean_eof_without_done_fails() -> TestResult {
    incomplete_native_stream_fails(agena_testkit::ModelProtocol::Ollama).await
}

/// Split one Responses SSE event into an HTTP body chunk. The client must
/// tolerate arbitrary TCP chunk boundaries, so this only shapes the bytes.
fn sse_frame(event: serde_json::Value) -> String {
    format!("data: {event}\n\n")
}

/// The streamed text remains visible after failure, but the completed items
/// cannot settle a run whose terminal response was truncated.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn responses_corrupt_terminal_after_completed_items_fails_the_run() -> TestResult {
    let frames = [
        sse_frame(json!({"type":"response.created","response":{"id":"resp_corrupt"}})),
        sse_frame(json!({"type":"response.output_item.added","output_index":0,
            "item":{"type":"reasoning","id":"rs_1","summary":[]}})),
        sse_frame(
            json!({"type":"response.reasoning_summary_text.delta","item_id":"rs_1",
            "output_index":0,"summary_index":0,"delta":"checked the sources"}),
        ),
        sse_frame(json!({"type":"response.output_item.done","output_index":0,
            "item":{"type":"reasoning","id":"rs_1","summary":[{"type":"summary_text","text":"checked the sources"}]}})),
        sse_frame(json!({"type":"response.output_item.added","output_index":1,
            "item":{"type":"message","id":"msg_1","role":"assistant","content":[]}})),
        sse_frame(
            json!({"type":"response.output_text.delta","item_id":"msg_1",
            "output_index":1,"content_index":0,"delta":"corrupt-terminal-answer"}),
        ),
        sse_frame(json!({"type":"response.output_item.done","output_index":1,
            "item":{"type":"message","id":"msg_1","role":"assistant","status":"completed",
                "content":[{"type":"output_text","text":"corrupt-terminal-answer"}]}})),
        // Truncated JSON: the gateway dies mid-frame on the terminator.
        "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"resp_corrupt\"".to_owned(),
    ];
    fixture()
        .run(move |case| async move {
            let step = case
            .model()
            .expect(RequestMatch::user_text("corrupt-terminal-marker"))
            // Raw bytes: the frames above are already SSE-framed, and the
            // last one is deliberately truncated JSON.
            .reply(Reply::raw_stream(200, frames.clone()));
            let user = case.user().new_session().await?;
            let result = user
                .send("corrupt-terminal-marker")
                .await?
                .wait_settled()
                .await?;
            step.finished().await?;
            result.assert_failed()?;
            ensure!(result.parts.iter().any(|part| part.kind == "error"
                && part.content["problem"]["code"] == "provider.invalid_response"
                && part.content["problem"]["category"] == "protocol_failure"));
            result.assert_assistant_text("corrupt-terminal-answer")?;
            Ok(())
        })
        .await
}
