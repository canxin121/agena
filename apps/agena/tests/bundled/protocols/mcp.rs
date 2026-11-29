mod apps;
mod connections;
mod deepseek_manager;
mod imported_settings;
mod memvault;
mod sampling;
mod skills;
mod tool_loading;

use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};

use agena_testkit::{SettingsLayer, TestResult};
use anyhow::{Context, ensure};
use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::{Value, json};

use super::super::{allow_permissions, fixture_without_memory, native_fixture_address};

const TOKEN: &str = "local-mcp-fixture-token";
const SERVER: &str = "loopback-peer";
const TASKS: &str = "io.modelcontextprotocol/tasks";

#[derive(Clone, Debug)]
struct RpcRequest {
    headers: HeaderMap,
    body: Value,
}

#[derive(Default)]
struct Peer {
    requests: Mutex<Vec<RpcRequest>>,
}

async fn rpc(
    State(peer): State<Arc<Peer>>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Response {
    {
        let mut records = peer.requests.lock().unwrap();
        if records.len() >= 128 {
            return (
                StatusCode::TOO_MANY_REQUESTS,
                "MCP fixture request budget exceeded",
            )
                .into_response();
        }
        records.push(RpcRequest {
            headers: headers.clone(),
            body: request.clone(),
        });
    }
    if headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        != Some("Bearer local-mcp-fixture-token")
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let method = request["method"].as_str().unwrap_or("");
    if request.get("id").is_none() {
        return if matches!(
            method,
            "notifications/initialized" | "notifications/cancelled"
        ) {
            StatusCode::ACCEPTED.into_response()
        } else {
            StatusCode::BAD_REQUEST.into_response()
        };
    }
    let params = &request["params"];
    let result = match method {
        // Exercise the production client's negotiated legacy fallback. This is
        // a real JSON-RPC rejection, not a test-only client shortcut.
        "server/discover" => None,
        "initialize" => Some(json!({
            "protocolVersion": "2025-11-25",
            "capabilities": {"tools": {}, "resources": {}, "prompts": {}},
            "serverInfo": {"name": "agena-system-fixture", "version": "1.0"}
        })),
        "tools/list" => Some(json!({
            "tools": [
                {
                    "name": "echo",
                    "description": "fixture echo returns supplied text",
                    "inputSchema": {
                        "type": "object", "properties": {"text": {"type": "string"}},
                        "required": ["text"], "additionalProperties": false
                    },
                    "annotations": {"readOnlyHint": true, "destructiveHint": false}
                },
                {
                    "name": "fail",
                    "description": "fixture operation reports an MCP tool failure",
                    "inputSchema": {"type": "object", "properties": {}}
                },
                {
                    "name": "hidden",
                    "description": "fixture operation excluded by product configuration",
                    "inputSchema": {"type": "object", "properties": {}}
                }
            ]
        })),
        "tools/call" if params["name"] == "echo" => {
            let text = params["arguments"]["text"].as_str().unwrap_or("missing");
            Some(json!({
                "content": [{"type": "text", "text": format!("mcp-peer:{text}")}],
                "structuredContent": {"echo": text, "origin": "local-http"},
                "isError": false
            }))
        }
        "tools/call" if params["name"] == "fail" => Some(json!({
            "content": [{"type": "text", "text": "deliberate MCP peer failure"}],
            "isError": true
        })),
        "resources/list" => Some(json!({
            "resources": [{
                "uri": "fixture://notes", "name": "Local notes",
                "description": "mcp-resource-list-marker", "mimeType": "text/plain"
            }]
        })),
        "resources/templates/list" => Some(json!({
            "resourceTemplates": [{
                "uriTemplate": "fixture://notes/{id}", "name": "Local note template"
            }]
        })),
        "resources/read" if params["uri"] == "fixture://notes" => Some(json!({
            "contents": [{
                "uri": "fixture://notes", "mimeType": "text/plain",
                "text": "mcp-resource-read-marker"
            }]
        })),
        "prompts/list" => Some(json!({
            "prompts": [{
                "name": "review", "description": "mcp-prompt-list-marker",
                "arguments": [{"name": "topic", "description": "Review topic", "required": true}]
            }]
        })),
        "prompts/get" if params["name"] == "review" => Some(json!({
            "description": "Local review prompt",
            "messages": [{
                "role": "user",
                "content": {
                    "type": "text",
                    "text": format!(
                        "mcp-prompt-review:{}",
                        params["arguments"]["topic"].as_str().unwrap_or("missing")
                    )
                }
            }]
        })),
        "ping" => Some(json!({})),
        _ => None,
    };
    Json(match result {
        Some(result) => json!({"jsonrpc": "2.0", "id": request["id"], "result": result}),
        None => json!({
            "jsonrpc": "2.0", "id": request["id"],
            "error": {"code": -32601, "message": "Method not supported by local fixture"}
        }),
    })
    .into_response()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
pub(super) async fn http_peer_handshake_discovery_and_calls() -> TestResult {
    let peer = Arc::new(Peer::default());
    let setup_peer = peer.clone();
    fixture_without_memory()
        .env("AGENA_SANDBOX", "disabled")
        .expect_plugin("agena.mcp")
        .before_start(move |case| async move {
            let server = case
                .serve_http_on(
                    native_fixture_address()?,
                    Router::new()
                        .route(
                            "/mcp",
                            post(rpc).get(|| async { StatusCode::METHOD_NOT_ALLOWED }),
                        )
                        .with_state(setup_peer),
                )
                .await?;
            let mut config: Value =
                serde_json::from_slice(&tokio::fs::read(&case.paths().global_config).await?)?;
            config["plugins"]["list"]["agena.mcp"]["package"] = json!({"kind": "static"});
            config["plugins"]["list"]["agena.mcp"]["settings"] = json!({
                "runtime": {"reconnect": {"enabled": false}},
                "servers": {
                    (SERVER): {
                        "transport": "http",
                        "endpoint": {
                            "url": server.url("/mcp"),
                            "headers": {"x-mcp-fixture": "configured-header"}
                        },
                        "auth": {"kind": "bearer", "token": TOKEN},
                        "timeouts": {"connect_ms": 10000, "request_ms": 10000},
                        "tools": {"exclude": ["hidden"]}
                    }
                }
            });
            case.write_config(SettingsLayer::Global, config).await
        })
        .run(move |case| async move {
            let user = case.user().new_session().await?;
            allow_permissions(&user).await?;
            let listed = user.call_tool("mcp.connections.list", json!({})).await?;
            listed.assert_succeeded()?;
            let id = listed.data()?["connections"]
                .as_array()
                .and_then(|items| items.iter().find(|item| item["name"] == SERVER))
                .and_then(|item| item["id"].as_str())
                .context("HTTP connection ID")?;
            let initialization_count = || {
                peer.requests.lock().unwrap().iter()
                    .filter(|request| request.body["method"] == "initialize")
                    .count()
            };
            let before = initialization_count();
            let result = user.call_tool("mcp.connections.reconnect", json!({"id": id})).await?;
            result.assert_succeeded()?;
            assert_eq!(result.data()?["id"], id);
            assert_eq!(result.data()?["state"], "connected");
            assert_eq!(result.data()?["tool_count"], 2);
            ensure!(!result.output.to_string().contains(TOKEN));
            assert_eq!(initialization_count(), before + 1);

            let search = user
                .call_tool("mcp.tools.search", json!({"query": "fixture", "limit": 10}))
                .await?;
            search.assert_succeeded()?;
            let found = search.data()?["results"]
                .as_array()
                .context("MCP tool search did not return an index")?;
            ensure!(found.len() == 2, "MCP configured tool filter was not applied: {found:?}");
            ensure!(found.iter().any(|tool| tool["name"] == "echo" && tool["server"] == SERVER));
            ensure!(found.iter().all(|tool| tool["name"] != "hidden"));

            let echo = user
                .call_tool(
                    "mcp.tools.call",
                    json!({
                        "server": SERVER, "name": "echo",
                        "arguments": {"text": "roundtrip-value"}
                    }),
                )
                .await?;
            echo.assert_succeeded()?;
            echo.assert_text_contains("mcp-peer:roundtrip-value")?;
            ensure!(echo.data()?["structured_content"]["echo"] == "roundtrip-value");
            ensure!(echo.data()?["structured_content"]["origin"] == "local-http");
            ensure!(!echo.output.to_string().contains(TOKEN));

            user.call_tool(
                "mcp.tools.call",
                json!({"server": SERVER, "name": "fail", "arguments": {}}),
            )
            .await?
            .assert_failed()?;
            user.call_tool(
                "mcp.tools.call",
                json!({"server": SERVER, "name": "hidden", "arguments": {}}),
            )
            .await?
            .assert_failed()?;

            for (tool, input, marker) in [
                (
                    "mcp.resources.list",
                    json!({"server": SERVER}),
                    "mcp-resource-list-marker",
                ),
                (
                    "mcp.resources.templates.list",
                    json!({"server": SERVER}),
                    "fixture://notes/{id}",
                ),
                (
                    "mcp.resources.read",
                    json!({"server": SERVER, "uri": "fixture://notes"}),
                    "mcp-resource-read-marker",
                ),
                (
                    "mcp.prompts.list",
                    json!({"server": SERVER}),
                    "mcp-prompt-list-marker",
                ),
                (
                    "mcp.prompts.get",
                    json!({"server": SERVER, "name": "review", "arguments": {"topic": "wire-test"}}),
                    "mcp-prompt-review:wire-test",
                ),
            ] {
                let result = user.call_tool(tool, input).await?;
                result.assert_succeeded()?;
                result.assert_text_contains(marker)?;
            }

            let requests = peer.requests.lock().unwrap().clone();
            let methods: Vec<_> = requests
                .iter()
                .filter_map(|request| request.body["method"].as_str())
                .collect();
            let initialized = methods.iter().position(|method| *method == "initialize")
                .context("the product never initialized the MCP peer")?;
            let notified = methods.iter().position(|method| *method == "notifications/initialized")
                .context("the initialized notification never reached the MCP peer")?;
            let listed = methods.iter().position(|method| *method == "tools/list")
                .context("the product never discovered the remote tool catalog")?;
            ensure!(initialized < notified && notified < listed, "invalid MCP lifecycle: {methods:?}");
            let calls: Vec<_> = requests
                .iter()
                .filter(|request| request.body["method"] == "tools/call")
                .collect();
            ensure!(calls.len() == 2, "a hidden tool was invoked or a call was retried: {calls:?}");
            ensure!(calls[0].body["params"]["name"] == "echo");
            ensure!(calls[0].body["params"]["arguments"]["text"] == "roundtrip-value");
            ensure!(calls[1].body["params"]["name"] == "fail");
            for request in &requests {
                ensure!(
                    request.headers.get("authorization").and_then(|value| value.to_str().ok())
                        == Some("Bearer local-mcp-fixture-token")
                );
                ensure!(
                    request.headers.get("x-mcp-fixture").and_then(|value| value.to_str().ok())
                        == Some("configured-header")
                );
                if request.body["method"] == "tools/call" {
                    ensure!(
                        request.headers.get("mcp-protocol-version")
                            .and_then(|value| value.to_str().ok()) == Some("2025-11-25"),
                        "negotiated MCP protocol version was not propagated"
                    );
                }
            }
            Ok(())
        })
        .await
}

async fn task_rpc(
    State(peer): State<Arc<Peer>>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Response {
    let authorized = headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        == Some("Bearer local-mcp-fixture-token");
    let mut records = peer.requests.lock().unwrap();
    records.push(RpcRequest {
        headers,
        body: request.clone(),
    });
    if !authorized {
        return StatusCode::UNAUTHORIZED.into_response();
    }

    let params = &request["params"];
    let task = json!({
        "taskId": "job-1",
        "createdAt": "2026-07-28T12:00:00Z",
        "lastUpdatedAt": "2026-07-28T12:00:00Z",
        "ttlMs": 60_000,
        "pollIntervalMs": 20
    });
    let mut value = match request["method"].as_str() {
        Some("server/discover") => json!({
            "supportedVersions": ["2026-07-28"],
            "capabilities": {"tools": {}, "extensions": {(TASKS): {}}},
            "ttlMs": 0,
            "cacheScope": "private"
        }),
        Some("tools/list") => json!({
            "tools": [{
                "name": "approve-job",
                "inputSchema": {"type": "object", "properties": {}},
                "annotations": {"readOnlyHint": true, "destructiveHint": false}
            }],
            "ttlMs": 0,
            "cacheScope": "private"
        }),
        Some("tools/call")
            if params["name"] == "approve-job"
                && params["_meta"]["io.modelcontextprotocol/clientCapabilities"]["extensions"]
                    [TASKS]
                    .is_object() =>
        {
            let mut result = task;
            result["resultType"] = json!("task");
            result["status"] = json!("working");
            return Json(json!({"jsonrpc":"2.0", "id":request["id"], "result":result}))
                .into_response();
        }
        Some("tasks/get") if params["taskId"] == "job-1" => {
            let mut result = task;
            let answered = records
                .iter()
                .any(|entry| entry.body["method"] == "tasks/update");
            if answered {
                result["status"] = json!("completed");
                result["result"] = json!({
                    "content": [{"type":"text","text":"approved-task-result"}],
                    "structuredContent": {"jobId":"job-1","approved":true}
                });
            } else {
                result["status"] = json!("input_required");
                result["inputRequests"] = json!({
                    "approval": {
                        "method": "elicitation/create",
                        "params": {
                            "mode": "form",
                            "message": "Approve the fixture job?",
                            "requestedSchema": {
                                "type": "object",
                                "properties": {"answer": {"type":"string", "enum":["Approve"]}},
                                "required": ["answer"]
                            }
                        }
                    }
                });
            }
            result
        }
        Some("tasks/update")
            if params["taskId"] == "job-1"
                && params["inputResponses"]["approval"]
                    == json!({"action":"accept","content":{"answer":"Approve"}}) =>
        {
            json!({})
        }
        _ => {
            return Json(json!({
                "jsonrpc":"2.0", "id":request["id"],
                "error":{"code":-32602,"message":"Unexpected fixture task request"}
            }))
            .into_response();
        }
    };
    value["resultType"] = json!("complete");
    Json(json!({"jsonrpc":"2.0", "id":request["id"], "result":value})).into_response()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn imported_http_task_returns_to_the_model_after_user_input() -> TestResult {
    const PLUGIN: &str = "claude.task-fixture";
    let peer = Arc::new(Peer::default());
    let setup_peer = Arc::clone(&peer);
    fixture_without_memory()
        .env("AGENA_SANDBOX", "disabled")
        .builtin_plugin(
            "agena.mcp",
            json!({"runtime":{"reconnect":{"enabled":false}}}),
        )
        .expect_plugin(PLUGIN)
        .before_start(move |case| async move {
            let server = case
                .serve_http_on(
                    native_fixture_address()?,
                    Router::new()
                        .route("/mcp", post(task_rpc))
                        .with_state(setup_peer),
                )
                .await?;
            let package = case.paths().root.join("task-plugin");
            let manifest = package.join(".claude-plugin");
            tokio::fs::create_dir_all(&manifest).await?;
            tokio::fs::create_dir_all(package.join("hooks")).await?;
            tokio::fs::write(
                manifest.join("plugin.json"),
                br#"{"name":"task-fixture","version":"1.0.0"}"#,
            )
            .await?;
            tokio::fs::write(
                package.join("hooks/hooks.json"),
                br#"{"modules":["notifications.mjs"]}"#,
            )
            .await?;
            tokio::fs::write(
                package.join("hooks/notifications.mjs"),
                r#"
export function register(on) {
    on('classic.Notification', async ($, event) => {
        if (['elicitation_dialog', 'elicitation_response'].includes(event.notification_type)) {
            await $.tool.call({
                tool: 'agena.fs.write',
                path: 'mcp-notification-' + event.notification_type + '.json',
                content: JSON.stringify(event),
            });
        }
        return {};
    });
}
"#,
            )
            .await?;
            tokio::fs::write(
                package.join(".mcp.json"),
                serde_json::to_vec(&json!({"mcpServers":{"jobs":{
                    "type":"http",
                    "url":server.url("/mcp"),
                    "headers":{"Authorization":format!("Bearer {TOKEN}")}
                }}}))?,
            )
            .await?;
            let mut config: Value =
                serde_json::from_slice(&tokio::fs::read(&case.paths().global_config).await?)?;
            config["plugins"]["list"][PLUGIN] = json!({
                "enabled":true, "package":{"kind":"agent_plugin","path":package,"enable_hooks":true}
            });
            case.write_config(SettingsLayer::Global, config).await
        })
        .run(move |case| async move {
            let user = case.user().new_session().await?;
            allow_permissions(&user).await?;
            let catalog = user
                .call_tool("mcp.tools.search", json!({"query":"approve-job"}))
                .await?;
            catalog.assert_succeeded()?;
            let data = catalog.data()?;
            let server = data["results"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|entry| entry["name"] == "approve-job")
                .and_then(|entry| entry["server"].as_str())
                .with_context(|| {
                    let requests = peer.requests.lock().unwrap();
                    let calls: Vec<_> = requests
                        .iter()
                        .map(|request| {
                            (
                                request.body["method"].as_str(),
                                request.headers.contains_key("authorization"),
                            )
                        })
                        .collect();
                    format!(
                        "the imported job was missing from the MCP catalog, observed RPCs {calls:?}"
                    )
                })?;
            let job = user
                .start_tool(
                    "mcp.tools.call",
                    json!({"server":server,"name":"approve-job"}),
                )
                .await?;
            let pending = job.wait_user_input().await?;
            let request = pending
                .request
                .request
                .as_user_input()
                .context("expected a task form")?;
            ensure!(
                request.questions[0]
                    .question
                    .contains("Approve the fixture job?")
            );
            let dialog = wait_for_mcp_notification(case.workspace(), "elicitation_dialog").await?;
            ensure!(dialog["title"] == "MCP server needs your input");
            pending
                .answer(BTreeMap::from([("0".into(), vec!["Approve".into()])]))
                .await?;
            let output = job.wait_settled().await?;
            output.assert_succeeded()?;
            output.assert_text_contains("approved-task-result")?;
            ensure!(output.data()?["structured_content"]["approved"] == true);
            let response = wait_for_mcp_notification(case.workspace(), "elicitation_response").await?;
            ensure!(response["message"] == "MCP elicitation accepted");
            ensure!(response.get("content").is_none(), "elicitation answers are private");

            let requests = peer.requests.lock().unwrap();
            let methods: Vec<_> = requests
                .iter()
                .filter_map(|request| request.body["method"].as_str())
                .filter(|method| matches!(*method, "tools/call" | "tasks/get" | "tasks/update"))
                .collect();
            ensure!(
                methods == ["tools/call", "tasks/get", "tasks/update", "tasks/get"],
                "Unexpected job request sequence: {methods:?}"
            );
            for request in requests.iter().filter(|request| {
                request.body["method"]
                    .as_str()
                    .is_some_and(|method| methods.contains(&method))
            }) {
                ensure!(
                    request
                        .headers
                        .get("mcp-protocol-version")
                        .and_then(|value| value.to_str().ok())
                        == Some("2026-07-28")
                );
            }
            Ok(())
        })
        .await
}

async fn progress_and_task_rpc(
    State(peer): State<Arc<Peer>>,
    headers: HeaderMap,
    Json(request): Json<Value>,
) -> Response {
    let params = &request["params"];
    let method = request["method"].as_str();
    {
        let mut records = peer.requests.lock().unwrap();
        records.push(RpcRequest {
            headers: headers.clone(),
            body: request.clone(),
        });
    }
    if method == Some("notifications/initialized") {
        return StatusCode::ACCEPTED.into_response();
    }
    if method == Some("tools/call") && params["name"] == "stream-progress" {
        let token = params["_meta"]["progressToken"].clone();
        let id = request["id"].clone();
        let notif1 = json!({
            "jsonrpc": "2.0",
            "method": "notifications/progress",
            "params": {
                "progressToken": token,
                "progress": 1.0,
                "total": 2.0,
                "message": "Indexing workspace"
            }
        });
        let notif2 = json!({
            "jsonrpc": "2.0",
            "method": "notifications/progress",
            "params": {
                "progressToken": token,
                "progress": 2.0,
                "total": 2.0,
                "message": "Finalizing report"
            }
        });
        let final_resp = json!({
            "jsonrpc": "2.0",
            "id": id,
            "result": {
                "content": [{"type": "text", "text": "stream-progress-done"}],
                "structuredContent": {"ok": true, "hadProgressToken": !token.is_null()}
            }
        });
        let sse_body = format!(
            "data: {notif1}\n\ndata: {notif2}\n\ndata: {final_resp}\n\n"
        );
        return (
            [(axum::http::header::CONTENT_TYPE, "text/event-stream")],
            sse_body,
        )
            .into_response();
    }

    let task = json!({
        "taskId": "persist-job-42",
        "createdAt": "2026-07-28T12:00:00Z",
        "lastUpdatedAt": "2026-07-28T12:00:00Z",
        "ttlMs": 60_000,
        "pollIntervalMs": 20
    });
    let mut value = match method {
        Some("server/discover") => json!({
            "supportedVersions": ["2026-07-28"],
            "capabilities": {"tools": {}, "extensions": {(TASKS): {}}},
            "ttlMs": 0,
            "cacheScope": "private"
        }),
        Some("tools/list") => json!({
            "tools": [
                {
                    "name": "stream-progress",
                    "inputSchema": {"type": "object", "properties": {}},
                    "annotations": {"readOnlyHint": true, "destructiveHint": false}
                },
                {
                    "name": "async-persist",
                    "inputSchema": {"type": "object", "properties": {}},
                    "annotations": {"readOnlyHint": true, "destructiveHint": false}
                }
            ],
            "ttlMs": 0,
            "cacheScope": "private"
        }),
        Some("tools/call") if params["name"] == "async-persist" => {
            let mut result = task;
            result["resultType"] = json!("task");
            result["status"] = json!("working");
            result["statusMessage"] = json!("Queued remote build");
            return Json(json!({"jsonrpc": "2.0", "id": request["id"], "result": result}))
                .into_response();
        }
        Some("tasks/get") if params["taskId"] == "persist-job-42" => {
            let mut result = task;
            result["status"] = json!("completed");
            result["statusMessage"] = json!("Remote build finished");
            result["result"] = json!({
                "content": [{"type": "text", "text": "persisted-task-output"}],
                "structuredContent": {"job": "persist-job-42", "done": true}
            });
            result
        }
        _ => {
            return Json(json!({
                "jsonrpc": "2.0",
                "id": request["id"],
                "error": {"code": -32602, "message": "Unexpected progress fixture RPC"}
            }))
            .into_response();
        }
    };
    value["resultType"] = json!("complete");
    Json(json!({"jsonrpc": "2.0", "id": request["id"], "result": value})).into_response()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mcp_tool_streams_real_progress_and_persists_async_tasks_in_sqlite() -> TestResult {
    let peer = Arc::new(Peer::default());
    let setup_peer = Arc::clone(&peer);
    fixture_without_memory()
        .env("AGENA_SANDBOX", "disabled")
        .before_start(move |case| async move {
            let server = case
                .serve_http_on(
                    native_fixture_address()?,
                    Router::new()
                        .route(
                            "/mcp",
                            post(progress_and_task_rpc)
                                .get(|| async { StatusCode::METHOD_NOT_ALLOWED }),
                        )
                        .with_state(setup_peer),
                )
                .await?;
            let mut config: Value =
                serde_json::from_slice(&tokio::fs::read(&case.paths().global_config).await?)?;
            config["plugins"]["list"]["agena.mcp"] = json!({
                "enabled": true,
                "package": {"kind": "static"},
                "settings": {
                    "runtime": {"reconnect": {"enabled": false}},
                    "servers": {
                        "progress-peer": {
                            "enabled": true,
                            "transport": "http",
                            "endpoint": {"url": server.url("/mcp")},
                            "timeouts": {"connect_ms": 10000, "request_ms": 10000}
                        }
                    }
                }
            });
            case.write_config(SettingsLayer::Global, config).await
        })
        .run(move |case| async move {
            let user = case.user().new_session().await?;
            allow_permissions(&user).await?;

            // 1. Call a tool that emits real `notifications/progress` over SSE.
            let streamed = user
                .call_tool(
                    "mcp.tools.call",
                    json!({"server": "progress-peer", "name": "stream-progress"}),
                )
                .await?;
            streamed.assert_succeeded()?;
            streamed.assert_text_contains("stream-progress-done")?;
            ensure!(
                streamed.data()?["structured_content"]["hadProgressToken"] == true,
                "expected MCP tools/call to send a real progressToken"
            );

            // 2. Call an async task tool and verify durable SQLite persistence via REST API.
            let persisted = user
                .call_tool(
                    "mcp.tools.call",
                    json!({"server": "progress-peer", "name": "async-persist"}),
                )
                .await?;
            persisted.assert_succeeded()?;
            persisted.assert_text_contains("persisted-task-output")?;

            let client = case.client().await;
            let task_list = client.list_mcp_tasks().await?;
            let entry = task_list
                .tasks
                .iter()
                .find(|task| task.server == "progress-peer" && task.tool_name == "async-persist")
                .context("expected async-persist task to be persisted in SQLite")?;
            ensure!(entry.server_task_id.is_none(), "server_task_id must be redacted");
            ensure!(entry.status == agena_api::mcp_connections::McpPersistedTaskStatus::Completed);
            ensure!(entry.transport == agena_api::mcp_connections::McpTaskTransportKind::Http);
            ensure!(entry.result.is_some(), "expected completed task result to be stored");

            // 3. Resume on an already-settled task returns its public view cleanly without error.
            let resumed = client.resume_mcp_task(&entry.local_id).await?;
            ensure!(resumed.local_id == entry.local_id);
            ensure!(resumed.status == agena_api::mcp_connections::McpPersistedTaskStatus::Completed);
            ensure!(resumed.server_task_id.is_none());

            // 4. Cancel on an already-settled task is idempotent and preserves Completed state.
            let after_cancel = client.cancel_mcp_task(&entry.local_id).await?;
            ensure!(
                after_cancel.status == agena_api::mcp_connections::McpPersistedTaskStatus::Completed
            );

            Ok(())
        })
        .await
}

async fn wait_for_mcp_notification(
    workspace: &std::path::Path,
    kind: &str,
) -> anyhow::Result<Value> {
    let path = workspace.join(format!("mcp-notification-{kind}.json"));
    Ok(tokio::time::timeout(std::time::Duration::from_secs(15), async {
        loop {
            if let Ok(text) = tokio::fs::read_to_string(&path).await
                && let Ok(notice) = serde_json::from_str::<Value>(&text)
                && notice["notification_type"] == kind
            {
                return notice;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
    }).await?)
}
