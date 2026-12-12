use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicUsize, Ordering},
};

use agena_failure::FailureCategory;
use agena_testkit::{
    ModelFeedbackKind, Reply, RequestMatch, SettingsLayer, TestAgenaBuilder, TestResult,
};
use anyhow::{Context, ensure};
use axum::{Router, http::StatusCode, routing::get};
use serde_json::{Value, json};

use super::super::{allow_permissions, fixture, native_fixture_address};

#[cfg(unix)]
mod takeover;

#[derive(Default)]
struct PrivatePeer {
    endpoint: OnceLock<String>,
    private_fetches: AtomicUsize,
}

fn configured_fixture(setup_peer: Arc<PrivatePeer>) -> TestAgenaBuilder {
    fixture()
        .expect_plugin("agena.web")
        // Keep the scripted turns focused on the HTTP and browser tool paths.
        .configure_global(|config| config["plugins"]["list"]["agena.memory"]["enabled"] = json!(false))
        .before_start(move |case| async move {
            let private_peer = setup_peer.clone();
            let server = case
                .serve_http_on(
                    native_fixture_address()?,
                    Router::new().route(
                        "/private",
                        get(move || {
                            let peer = private_peer.clone();
                            async move {
                                peer.private_fetches.fetch_add(1, Ordering::SeqCst);
                                "a public fetch must never reach this private fixture"
                            }
                        }),
                    ),
                )
                .await?;
            setup_peer.endpoint.set(server.base_url()).unwrap();
            let mut config: Value =
                serde_json::from_slice(&tokio::fs::read(&case.paths().global_config).await?)?;
            config["plugins"]["list"]["agena.web"]["package"] = json!({"kind": "static"});
            config["plugins"]["list"]["agena.web"]["settings"] = json!({
                "network": {"proxy": ""},
                "search": {
                    "default_limit": 2,
                    "max_limit": 4
                }
            });
            case.write_config(SettingsLayer::Global, config).await
        })
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
pub(super) async fn web_plugin_validation_query_and_private_fetch_boundaries() -> TestResult {
    let peer = Arc::new(PrivatePeer::default());
    configured_fixture(peer.clone())
        .run(move |case| async move {
            let user = case.user().new_session().await?;
            allow_permissions(&user).await?;

            // 1. Local crawl query works in-process without external search services.
            let query_result = user
                .call_tool("web.query", json!({"query": "local-index-probe"}))
                .await?;
            query_result.assert_succeeded()?;
            let data = query_result.data()?;
            let results = data["results"]
                .as_array()
                .context("web.query output has no result list")?;
            ensure!(
                results.is_empty(),
                "empty store returned unexpected hits: {data}"
            );

            // 2. Built-in HTML search validates limits, engine names, and domain filters before network I/O.
            for invalid_input in [
                json!({"query": "invalid-limit", "max_results": 0}),
                json!({"query": "removed-provider", "engine": "searxng"}),
                json!({"query": "bad-domain", "allowed_domains": ["https://example.com"]}),
            ] {
                let invalid = user.call_tool("web.search", invalid_input).await?;
                invalid.assert_failure_kind(ModelFeedbackKind::InvalidInput)?;
            }

            // 3. Ordinary web.fetch denies private/loopback targets before connecting.
            let private_url = format!(
                "{}/private",
                peer.endpoint
                    .get()
                    .context("private fixture endpoint missing")?
            );
            let private = user
                .call_tool(
                    "web.fetch",
                    json!({"url": private_url, "render_js": false, "use_cache": false}),
                )
                .await?;
            private.assert_failure_kind(ModelFeedbackKind::PermissionDenied)?;
            assert_eq!(
                private.failure()?.category,
                FailureCategory::PermissionDenied
            );
            ensure!(peer.private_fetches.load(Ordering::SeqCst) == 0);

            // 4. Explicit JavaScript rendering requires the agena.browser plugin to be enabled.
            let mut config: Value =
                serde_json::from_slice(&tokio::fs::read(&case.paths().global_config).await?)?;
            config["plugins"]["list"]["agena.browser"]["package"] = json!({"kind": "static"});
            config["plugins"]["list"]["agena.browser"]["enabled"] = json!(false);
            case.write_config(SettingsLayer::Global, config).await?;
            case.settings().reload_and_wait().await?;
            let render_without_browser = user
                .call_tool(
                    "web.fetch",
                    json!({
                        "url": "https://example.org",
                        "render_js": true,
                        "use_cache": false
                    }),
                )
                .await?;
            render_without_browser.assert_failure_kind(ModelFeedbackKind::InvalidInput)?;
            assert_eq!(
                render_without_browser.failure()?.code.as_str(),
                "tool.configuration_required"
            );
            ensure!(peer.private_fetches.load(Ordering::SeqCst) == 0);

            // 5. Removed external search provider and web browser settings are rejected on reload.
            for (label, invalid_settings) in [
                ("search.provider", json!({"search": {"provider": "tavily"}})),
                ("browser", json!({"browser": {"enabled": true}})),
            ] {
                let mut config: Value =
                    serde_json::from_slice(&tokio::fs::read(&case.paths().global_config).await?)?;
                config["plugins"]["list"]["agena.web"]["settings"] = invalid_settings;
                case.write_config(SettingsLayer::Global, config).await?;
                case.settings().reload_and_wait().await?;
                let plugin = user.client().plugin_inspect("agena.web").await?.plugin;
                let blocked = plugin
                    .activation
                    .and_then(|activation| activation.blocked)
                    .with_context(|| {
                        format!("removed {label} setting did not block web plugin activation")
                    })?;
                assert_eq!(blocked.code, "preparation_failed");
            }
            ensure!(peer.private_fetches.load(Ordering::SeqCst) == 0);
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_search_denial_and_tool_approval_precede_http() -> TestResult {
    let peer = Arc::new(PrivatePeer::default());
    configured_fixture(peer.clone())
        .run(move |case| async move {
            let user = case.user().new_session().await?;
            allow_permissions(&user).await?;
            let mut policy =
                serde_json::to_value(user.snapshot().await?.execution.selected_permission)?;
            policy["network"] =
                serde_json::to_value(agena_domain::NetworkPermissionConfig::offline())?;
            user.client()
                .set_session_permission(user.id(), serde_json::from_value(policy)?)
                .await?;

            let denied = user
                .call_tool(
                    "web.search",
                    json!({"query":"denied-search-must-not-reach-network","engine":"duckduckgo"}),
                )
                .await?;
            denied.assert_failure_kind(ModelFeedbackKind::PermissionDenied)?;
            ensure!(
                user.snapshot()
                    .await?
                    .session
                    .state
                    .pending_interactive_requests()
                    .is_empty()
            );
            assert_eq!(peer.private_fetches.load(Ordering::SeqCst), 0);

            allow_permissions(&user).await?;
            let mut policy =
                serde_json::to_value(user.snapshot().await?.execution.selected_permission)?;
            // The fixture fills both spellings; the invoked name is matched
            // first, so both entries must require the same approval.
            for name in ["web.search", "agena.web.search"] {
                policy["tools"]["names"][name] = json!("ask");
            }
            user.client()
                .set_session_permission(user.id(), serde_json::from_value(policy)?)
                .await?;

            let run = user
                .start_tool(
                    "web.search",
                    json!({"query":"declined-search-must-not-reach-network","engine":"duckduckgo"}),
                )
                .await?;
            let permission = run.wait_permission().await?;
            let presented = serde_json::to_value(&permission.request.request)?;
            assert_eq!(presented.pointer("/action/kind"), Some(&json!("tool")));
            assert_eq!(
                presented.pointer("/action/tool_name"),
                Some(&json!("web.search"))
            );
            permission.mark_presented().await?;
            permission.deny_once().await?;
            let declined = run.wait_settled().await?;
            declined.assert_failure_kind(ModelFeedbackKind::UserDeclined)?;
            assert_eq!(peer.private_fetches.load(Ordering::SeqCst), 0);
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
pub(super) async fn browser_open_validates_typed_targets_before_browser_or_network_io() -> TestResult
{
    let peer = Arc::new(PrivatePeer::default());
    configured_fixture(peer.clone())
        .expect_plugin("agena.browser")
        .configure_global(|config| config["sandbox"] = json!(false))
        .run(move |case| async move {
            let user = case.user().new_session().await?;
            allow_permissions(&user).await?;
            let private_url = format!(
                "{}/private",
                peer.endpoint.get().context("fixture endpoint")?
            );
            for input in [
                json!({}),
                json!({"url":"","preview_id":null}),
                json!({"preview_id":"  "}),
                json!({"url":private_url,"preview_id":"preview-1"}),
            ] {
                let invalid = user.call_tool("browser.open", input).await?;
                invalid.assert_failure_kind(ModelFeedbackKind::InvalidInput)?;
                assert_eq!(peer.private_fetches.load(Ordering::SeqCst), 0);
            }

            // These are syntactically valid single targets. They reach their
            // distinct authorization checks and must be classified as policy
            // denials, before Chrome can be acquired or contacted.
            let public_target = user
                .call_tool("browser.open", json!({"url":format!("  {private_url}  ")}))
                .await?;
            public_target.assert_failure_kind(ModelFeedbackKind::PermissionDenied)?;
            let unowned_preview = user
                .call_tool("browser.open", json!({"preview_id":"  preview-1  "}))
                .await?;
            unowned_preview.assert_failure_kind(ModelFeedbackKind::PermissionDenied)?;
            assert_eq!(peer.private_fetches.load(Ordering::SeqCst), 0);
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn web_tool_approval_auto_allow_once_cancel_fetch_many_and_remote_dns_proxy() -> TestResult {
    let peer = Arc::new(PrivatePeer::default());
    configured_fixture(peer.clone())
        .configure_global(|config| config["sandbox"] = json!(false))
        .run(move |case| async move {
            let user = case.user().new_session().await?;
            allow_permissions(&user).await?;

            async fn set_tool_mode(
                user: &agena_testkit::UserSession,
                tool: &str,
                mode: &str,
            ) -> anyhow::Result<()> {
                let mut policy =
                    serde_json::to_value(user.snapshot().await?.execution.selected_permission)?;
                policy["tools"]["names"][tool] = json!(mode);
                if let Some(short) = tool.strip_prefix("agena.") {
                    policy["tools"]["names"][short] = json!(mode);
                }
                policy["approval_model"] = json!({
                    "provider": "testkit",
                    "adapter": "openai_responses",
                    "model": "fake-model"
                });
                user.client()
                    .set_session_permission(user.id(), serde_json::from_value(policy)?)
                    .await?;
                Ok(())
            }

            // 1. `tools: ask` + AllowOnce succeeds once and does not leak to the next call.
            set_tool_mode(&user, "agena.web.query", "ask").await?;
            let first = user
                .start_tool("web.query", json!({"query": "allow-once-first"}))
                .await?;
            let approval = first.wait_permission().await?;
            approval.allow_once().await?;
            first.wait_settled().await?.assert_succeeded()?;

            let second = user
                .start_tool("web.query", json!({"query": "allow-once-must-not-leak"}))
                .await?;
            let second_approval = second.wait_permission().await?;
            second_approval.deny_once().await?;
            second
                .wait_settled()
                .await?
                .assert_failure_kind(ModelFeedbackKind::UserDeclined)?;

            // 2. Cancelling a run during pending tool approval clears pending state.
            set_tool_mode(&user, "agena.web.search", "ask").await?;
            let cancel_call = case
                .model()
                .expect(RequestMatch::user_text("cancel-while-pending"))
                .reply(Reply::tool_call(
                    "call_cancel_pending_search",
                    "web.search",
                    json!({"query": "cancel-while-pending", "engine": "duckduckgo"}),
                ));
            let cancelled = user.send("cancel-while-pending").await?;
            let _pending = cancelled.wait_permission().await?;
            cancelled.cancel().await?;
            cancelled.wait_settled().await?.assert_cancelled()?;
            cancel_call.finished().await?;
            ensure!(
                user.snapshot()
                    .await?
                    .session
                    .state
                    .pending_interactive_requests()
                    .is_empty(),
                "cancelled permission remained pending"
            );

            // 3. `tools: auto` model-review approves once, then rejects once.
            set_tool_mode(&user, "agena.web.query", "auto").await?;
            {
                let model = case.model();
                let call = model
                    .expect(RequestMatch::user_text("auto-query-approve").streaming(true))
                    .reply(Reply::tool_call(
                        "call_auto_query_ok",
                        "web.query",
                        json!({"query": "auto-approved-query"}),
                    ));
                let review = model
                    .expect(
                        RequestMatch::any()
                            .declares_function("approve_action")
                            .streaming(false),
                    )
                    .after(&call)
                    .reply(Reply::approve("controlled local approval"));
                model
                    .expect(RequestMatch::tool_output("call_auto_query_ok"))
                    .after(&review)
                    .reply(Reply::text("auto-query-approved"));
                let run = user.send("auto-query-approve").await?;
                run.wait_settled().await?.assert_succeeded()?;
            }
            {
                let model = case.model();
                let call = model
                    .expect(RequestMatch::user_text("auto-query-reject").streaming(true))
                    .reply(Reply::tool_call(
                        "call_auto_query_deny",
                        "web.query",
                        json!({"query": "auto-rejected-query"}),
                    ));
                let review = model
                    .expect(
                        RequestMatch::any()
                            .declares_function("approve_action")
                            .streaming(false),
                    )
                    .after(&call)
                    .reply(Reply::block(
                        "Destructive or irreversible damage",
                        "controlled local rejection",
                    ));
                model
                    .expect(RequestMatch::tool_output("call_auto_query_deny"))
                    .after(&review)
                    .check_tool_output_contains("call_auto_query_deny", "permission")
                    .reply(Reply::text("auto-query-rejected"));
                let run = user.send("auto-query-reject").await?;
                run.wait_settled().await?.assert_succeeded()?;
            }

            // 4. `web.fetch_many` AllowOnce still enforces the private/loopback guard.
            set_tool_mode(&user, "agena.web.fetch_many", "ask").await?;
            let private_url = format!(
                "{}/private",
                peer.endpoint
                    .get()
                    .context("private fixture endpoint missing")?
            );
            let fetch_many = user
                .start_tool(
                    "web.fetch_many",
                    json!({"urls": [private_url], "render_js": false, "use_cache": false}),
                )
                .await?;
            let fm_approval = fetch_many.wait_permission().await?;
            assert_eq!(peer.private_fetches.load(Ordering::SeqCst), 0);
            fm_approval.allow_once().await?;
            let fm_result = fetch_many.wait_settled().await?;
            fm_result.assert_failure_kind(ModelFeedbackKind::PermissionDenied)?;
            assert_eq!(
                peer.private_fetches.load(Ordering::SeqCst),
                0,
                "tool AllowOnce bypassed private-address guard on web.fetch_many"
            );

            // 5. A proxy that cannot pin destination IPs blocks plugin activation.
            let proxy_hits = Arc::new(AtomicUsize::new(0));
            let proxy_counter = proxy_hits.clone();
            let proxy = case
                .serve_http(Router::new().fallback(move || {
                    let hits = proxy_counter.clone();
                    async move {
                        hits.fetch_add(1, Ordering::SeqCst);
                        (StatusCode::BAD_GATEWAY, "proxy must never be contacted")
                    }
                }))
                .await?;
            let mut config: Value =
                serde_json::from_slice(&tokio::fs::read(&case.paths().global_config).await?)?;
            config["plugins"]["list"]["agena.web"]["settings"] = json!({
                "network": {"proxy": proxy.base_url()}
            });
            case.write_config(SettingsLayer::Global, config).await?;
            case.settings().reload_and_wait().await?;
            let plugin = user.client().plugin_inspect("agena.web").await?.plugin;
            let blocked = plugin
                .activation
                .and_then(|activation| activation.blocked)
                .context("remote-DNS proxy did not block web plugin activation")?;
            assert_eq!(blocked.code, "initialization_failed");
            let logs = user.client().plugin_logs("agena.web", None, 100).await?;
            ensure!(
                logs.logs.iter().any(|entry| {
                    entry.source == "init"
                        && entry.message.contains("network.proxy")
                        && entry.message.contains("local DNS")
                }),
                "web plugin initialization did not diagnose the proxy constraint"
            );

            allow_permissions(&user).await?;
            for offline in [false, true] {
                let mut policy =
                    serde_json::to_value(user.snapshot().await?.execution.selected_permission)?;
                policy["network"] = if offline {
                    serde_json::to_value(agena_domain::NetworkPermissionConfig::offline())?
                } else {
                    json!({"default": "allow"})
                };
                user.client()
                    .set_session_permission(user.id(), serde_json::from_value(policy)?)
                    .await?;
                let denied = user
                    .call_tool(
                        "web.search",
                        json!({"query": format!("remote-dns-proxy-{offline}")}),
                    )
                    .await?;
                denied.assert_failure_kind(ModelFeedbackKind::ToolUnavailable)?;
                assert_eq!(
                    proxy_hits.load(Ordering::SeqCst),
                    0,
                    "remote-DNS proxy was contacted (offline={offline})"
                );
            }
            Ok(())
        })
        .await
}
