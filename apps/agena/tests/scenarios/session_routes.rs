//! Real HTTP session-storage cleanup, session overview/tree summary states,
//! and ACP session permission/rules/export/agent-route scenarios.

use std::time::Duration;

use agena_testkit::{Reply, RequestMatch, TestResult};
use anyhow::{Context, ensure};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};

use super::fixture;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_storage_cleanup_removes_owned_history_through_http() -> TestResult {
    fixture()
        .case_timeout(Duration::from_secs(90))
        .run(|case| async move {
            let step = case
                .model()
                .expect(RequestMatch::user_text("Owned history"))
                .reply(Reply::text("Stored reply"));
            let user = case.user().new_session().await?;
            user.send("Owned history")
                .await?
                .wait_settled()
                .await?
                .assert_succeeded()?;
            step.finished().await?;

            let http = case.http().await;
            let path = format!("/api/v1/sessions/{}/storage", user.id());
            let selection = json!({"purge": true});
            let preview: Value = http
                .send_json(Method::POST, &format!("{path}/preview"), &selection)
                .await?
                .require_success()?
                .json()?;
            assert_eq!(preview["keeps_shared_history"], false);
            ensure!(preview["database_bytes"].as_u64().unwrap_or(0) > 0);

            let accepted: Value = http
                .send_json(
                    Method::POST,
                    &format!("{path}/cleanup"),
                    &json!({"token": preview["token"], "selection": selection}),
                )
                .await?
                .require_success()?
                .json()?;
            assert_eq!(accepted["id"], preview["token"]);

            let completed = tokio::time::timeout(Duration::from_secs(10), async {
                let operation_path = format!("{path}/operation");
                loop {
                    let op: Value = http.get(&operation_path).await?.require_success()?.json()?;
                    if op["state"] != "running" {
                        return Ok::<Value, anyhow::Error>(op);
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .context("storage cleanup operation timed out")??;
            assert_eq!(completed["state"], "completed", "{completed}");
            assert_eq!(
                completed["database_bytes_removed"],
                preview["database_bytes"]
            );

            let detail: Value = http.get(&path).await?.require_success()?.json()?;
            assert_eq!(detail["deleted"], true);
            let inventory: Value = http
                .get("/api/v1/session-storage?refresh=true")
                .await?
                .require_success()?
                .json()?;
            assert_eq!(inventory["total"], 0);
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_overview_and_tree_reflect_running_failed_favorite_and_fork_states() -> TestResult {
    fixture()
        .case_timeout(Duration::from_secs(90))
        .run(|case| async move {
            let http = case.http().await;
            let favorite = case.user().new_session().await?;
            http.send_json(
                Method::PUT,
                &format!("/api/v1/sessions/{}", favorite.id()),
                &json!({"favorite": true}),
            )
            .await?
            .require_success()?;

            let running = case.user().new_session().await?;
            let held = case
                .model()
                .expect(RequestMatch::user_text("overview-running-marker"))
                .reply(Reply::text("held").held());
            let running_handle = running.send("overview-running-marker").await?;
            held.observed().await?;

            let failed = case.user().new_session().await?;
            http.send_json(
                Method::PUT,
                &format!("/api/v1/sessions/{}", failed.id()),
                &json!({"favorite": true}),
            )
            .await?
            .require_success()?;
            let fail_step = case
                .model()
                .expect(RequestMatch::user_text("overview-failed-marker"))
                .reply(Reply::raw_json(
                    400,
                    json!({"error": {"message": "synthetic overview failure"}}),
                ));
            let failed_run = failed.send("overview-failed-marker").await?;
            failed_run.wait_settled().await?.assert_failed()?;
            fail_step.finished().await?;

            let child_id = http
                .send_json(
                    Method::POST,
                    &format!("/api/v1/sessions/{}/fork", running.id()),
                    &json!({}),
                )
                .await?
                .require_success()?
                .json::<Value>()?["session"]["id"]
                .as_i64()
                .context("fork id")?;

            let overview: Value = http
                .get("/api/v1/sessions/overview")
                .await?
                .require_success()?
                .json()?;
            let ids = |list: &Value| -> Vec<i64> {
                list.as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|item| item["id"].as_i64())
                    .collect()
            };
            ensure!(
                ids(&overview["running"]).contains(&running.id()),
                "{overview}"
            );
            ensure!(
                ids(&overview["attention"]).contains(&failed.id()),
                "{overview}"
            );
            let favs = ids(&overview["favorites"]);
            ensure!(
                favs.contains(&favorite.id()) && favs.contains(&failed.id()),
                "{overview}"
            );

            let tree: Value = http
                .get(&format!("/api/v1/sessions/tree/{}", running.id()))
                .await?
                .require_success()?
                .json()?;
            assert_eq!(ids(&tree), vec![running.id(), child_id]);

            held.release();
            running_handle.wait_settled().await?.assert_succeeded()?;
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_session_permission_updates_rules_export_and_agent_routes() -> TestResult {
    fixture()
        .case_timeout(Duration::from_secs(90))
        .run(|case| async move {
            let http = case.http().await;
            let ws: Value = http
                .send_json(
                    Method::POST,
                    "/api/v1/workspaces/resolve",
                    &json!({"path": case.workspace(), "create_if_missing": true}),
                )
                .await?
                .require_success()?
                .json()?;
            let workspace_id = ws["id"].as_i64().context("workspace id")?;

            let created: Value = http
                .send_json(
                    Method::POST,
                    "/api/v1/acp/sessions",
                    &json!({
                        "workspace_id": workspace_id,
                        "title": "ACP Permissions Test",
                        "external_agent": "antigravity"
                    }),
                )
                .await?
                .require_success()?
                .json()?;
            let sid = created["id"].as_i64().context("acp sid")?;
            ensure!(agena_domain::is_acp_session_id(sid));

            // Update ACP session permission + 404 on missing session.
            let updated: Value = http
                .send_json(
                    Method::PUT,
                    &format!("/api/v1/acp/sessions/{sid}/permission"),
                    &json!({
                        "permission": { "path": { "workspace": "readonly", "external": "deny" } }
                    }),
                )
                .await?
                .require_success()?
                .json()?;
            assert_eq!(
                updated["execution"]["selected_permission"]["path"]["workspace"],
                "readonly"
            );
            let missing_resp = http
                .send_json(
                    Method::PUT,
                    &format!("/api/v1/acp/sessions/{}/permission", sid + 9_999),
                    &json!({"permission": {"path": {"workspace": "readonly"}}}),
                )
                .await?;
            assert_eq!(missing_resp.status, StatusCode::NOT_FOUND);

            // ACP permission-rules listing route.
            let rules: Value = http
                .get("/api/v1/acp/permission-rules")
                .await?
                .require_success()?
                .json()?;
            ensure!(rules["items"].is_array());

            // Alternate workspace layered permission settings propagate to ACP sessions.
            let alt_ws_path = case.paths().root.join("alt-project");
            tokio::fs::create_dir_all(&alt_ws_path).await?;
            let alt_ws: Value = http
                .send_json(
                    Method::POST,
                    "/api/v1/workspaces/resolve",
                    &json!({"path": alt_ws_path, "create_if_missing": true}),
                )
                .await?
                .require_success()?
                .json()?;
            let alt_ws_id = alt_ws["id"].as_i64().context("alt ws id")?;
            let alt_profile: Value = http
                .get(&format!(
                    "/api/v1/settings/layers/workspace?path=permission_profile&workspace_id={alt_ws_id}"
                ))
                .await?
                .require_success()?
                .json()?;
            assert_eq!(alt_profile["workspace_id"], alt_ws_id);
            http.send_json(
                Method::PUT,
                &format!("/api/v1/settings/layers/workspace?workspace_id={alt_ws_id}"),
                &json!({
                    "path": "permission",
                    "value": {
                        "path": { "workspace": "readonly", "external": "deny" },
                        "tools": { "default": "deny" }
                    }
                }),
            )
            .await?
            .require_success()?;

            let alt_acp: Value = http
                .send_json(
                    Method::POST,
                    "/api/v1/acp/sessions",
                    &json!({
                        "workspace_id": alt_ws_id,
                        "title": "Alt Workspace ACP",
                        "external_agent": "antigravity"
                    }),
                )
                .await?
                .require_success()?
                .json()?;
            let alt_sid = alt_acp["id"].as_i64().context("alt acp sid")?;
            let alt_state: Value = http
                .get(&format!("/api/v1/acp/sessions/{alt_sid}/state"))
                .await?
                .require_success()?
                .json()?;
            assert_eq!(
                alt_state["execution"]["inherited_permission"]["path"]["workspace"],
                "readonly"
            );
            assert_eq!(
                alt_state["execution"]["effective_permission"]["tools"]["default"],
                "deny"
            );

            // Prompts & profile update on ACP session.
            http.send_json(
                Method::PUT,
                &format!("/api/v1/acp/sessions/{sid}"),
                &json!({
                    "prompts": { "inline": [{ "id": "acp-note", "body": "Prefer concise answers." }] },
                    "profile": "main"
                }),
            )
            .await?
            .require_success()?;
            let acp_state_after: Value = http
                .get(&format!("/api/v1/acp/sessions/{sid}/state"))
                .await?
                .require_success()?
                .json()?;
            assert_eq!(acp_state_after["execution"]["profile"], "main");
            assert_eq!(
                acp_state_after["execution"]["prompts"]["inline"][0]["id"],
                "acp-note"
            );

            // Shell processes & inline-ui scope checks.
            let processes: Value = http
                .get(&format!("/api/v1/acp/sessions/{sid}/shell/processes"))
                .await?
                .require_success()?
                .json()?;
            assert_eq!(processes, json!([]));
            assert_eq!(
                http.get("/api/v1/acp/sessions/1/shell/processes").await?.status,
                StatusCode::NOT_FOUND
            );
            let missing_ui = http
                .get(&format!("/api/v1/acp/sessions/{sid}/inline-ui/ui_1"))
                .await?;
            assert_eq!(missing_ui.status, StatusCode::NOT_FOUND);
            ensure!(
                String::from_utf8_lossy(&missing_ui.body).contains("Inline content is unavailable")
            );

            // NDJSON archive export.
            let export_resp = http
                .get(&format!("/api/v1/acp/sessions/{sid}/export"))
                .await?
                .require_success()?;
            assert_eq!(
                export_resp
                    .headers
                    .get("content-type")
                    .and_then(|v| v.to_str().ok()),
                Some("application/x-ndjson")
            );
            let export_text = String::from_utf8(export_resp.body)?;
            let lines: Vec<&str> = export_text
                .lines()
                .filter(|l| !l.trim().is_empty())
                .collect();
            ensure!(lines.len() >= 2, "expected archive header and footer: {export_text}");
            for line in lines {
                let parsed: Value = serde_json::from_str(line)?;
                ensure!(parsed.is_object());
            }

            // Agent-level ACP auth & provider validation.
            assert_eq!(
                http.send_json(
                    Method::POST,
                    "/api/v1/acp/agents/INVALID_SLUG/auth",
                    &json!({"action": "inspect", "terminal": false}),
                )
                .await?
                .status,
                StatusCode::BAD_REQUEST
            );
            assert_eq!(
                http.get("/api/v1/acp/agents/INVALID_SLUG/providers")
                    .await?
                    .status,
                StatusCode::BAD_REQUEST
            );
            let missing_auth = http
                .send_json(
                    Method::POST,
                    "/api/v1/acp/agents/unconfigured-agent/auth",
                    &json!({"action": "inspect", "terminal": false}),
                )
                .await?;
            assert_eq!(missing_auth.status, StatusCode::BAD_REQUEST);
            ensure!(
                String::from_utf8_lossy(&missing_auth.body)
                    .contains("is not configured or is disabled")
            );
            let missing_providers = http
                .get("/api/v1/acp/agents/unconfigured-agent/providers")
                .await?;
            assert_eq!(missing_providers.status, StatusCode::BAD_REQUEST);
            ensure!(
                String::from_utf8_lossy(&missing_providers.body)
                    .contains("is not configured or is disabled")
            );
            Ok(())
        })
        .await
}
