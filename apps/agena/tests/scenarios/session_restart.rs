//! Real HTTP crash-recovery, stream-reconnect, fork-boundary, compaction,
//! subagent-delegation, and isolated Linux service-manager lifecycle scenarios.

use std::time::Duration;

use agena_api::resource::RunOptions;
use agena_testkit::{Reply, RequestMatch, TestResult};
use anyhow::{Context, ensure};
use futures_util::StreamExt;
use reqwest::Method;
use serde_json::{Value, json};

use super::fixture;

async fn read_sse_events_until_eof(
    mut response: reqwest::Response,
    deadline: Duration,
) -> anyhow::Result<Vec<(Option<String>, Value)>> {
    let raw = tokio::time::timeout(deadline, async {
        let mut buf = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            buf.extend_from_slice(&chunk);
            ensure!(buf.len() <= 2 * 1024 * 1024, "SSE stream exceeded 2 MiB");
        }
        Ok::<_, anyhow::Error>(buf)
    })
    .await
    .context("SSE stream did not reach EOF before deadline")??;
    parse_sse_frames(&String::from_utf8(raw)?)
}

fn parse_sse_frames(text: &str) -> anyhow::Result<Vec<(Option<String>, Value)>> {
    let mut events = Vec::new();
    for frame in text.replace("\r\n", "\n").split("\n\n") {
        let mut name = None;
        let mut data = Vec::new();
        for line in frame.lines() {
            if let Some(rest) = line.strip_prefix("event:") {
                name = Some(rest.trim().to_owned());
            } else if let Some(rest) = line.strip_prefix("data:") {
                data.push(rest.trim_start());
            }
        }
        if !data.is_empty() {
            events.push((name, serde_json::from_str(&data.join("\n"))?));
        }
    }
    Ok(events)
}

async fn read_first_sse_event(
    response: reqwest::Response,
    deadline: Duration,
) -> anyhow::Result<(Option<String>, Value)> {
    let mut stream = response.bytes_stream();
    let mut buf = Vec::new();
    tokio::time::timeout(deadline, async {
        while let Some(chunk) = stream.next().await {
            buf.extend_from_slice(&chunk?);
            let text = String::from_utf8_lossy(&buf).replace("\r\n", "\n");
            if let Some((frame, _)) = text.split_once("\n\n") {
                let events = parse_sse_frames(frame)?;
                if let Some(first) = events.into_iter().next() {
                    return Ok(first);
                }
            }
        }
        anyhow::bail!("SSE stream closed before emitting its initial event")
    })
    .await
    .context("SSE stream timed out before initial event")?
}

async fn wait_session_idle(
    http: &agena_testkit::TestHttpClient,
    session_id: i64,
    deadline: Duration,
) -> anyhow::Result<Value> {
    let started = std::time::Instant::now();
    loop {
        let state: Value = http
            .get(&format!("/api/v1/sessions/{session_id}/state"))
            .await?
            .require_success()?
            .json()?;
        let kind = state["session"]["state"]["kind"].as_str().unwrap_or("");
        if matches!(kind, "ready" | "failed" | "idle") {
            return Ok(state);
        }
        ensure!(
            started.elapsed() < deadline,
            "session {session_id} stayed in state {kind:?}: {state}"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_reconciles_abandoned_attempt_before_first_session_read() -> TestResult {
    fixture()
        .case_timeout(Duration::from_secs(90))
        .run(|case| async move {
            let model = case.model();
            let held = model
                .expect(RequestMatch::user_text("hold until the server crashes"))
                .reply(Reply::text("never-released").held());

            let user = case.user().new_session().await?;
            let sid = user.id();
            let _run = user.send("hold until the server crashes").await?;
            held.observed().await?;

            let before = case.client().await.server_identity().await?;
            case.crash().await?;
            held.disconnected().await?;
            case.restart().await?;
            let after = case.client().await.server_identity().await?;
            ensure!(after.id != before.id && after.instance_id == before.instance_id);

            // First read after restart must already report failed/interrupted without polling.
            let http = case.http().await;
            let state: Value = http
                .get(&format!("/api/v1/sessions/{sid}/state"))
                .await?
                .require_success()?
                .json()?;
            ensure!(
                state["session"]["state"]["kind"] == "failed",
                "stale first projection after crash recovery: {state}"
            );
            let parts: Value = http
                .get(&format!("/api/v1/sessions/{sid}/parts?limit=64"))
                .await?
                .require_success()?
                .json()?;
            let user_part = parts["parts"]
                .as_array()
                .context("parts array")?
                .iter()
                .find(|p| p["role"] == "user" && p["message_boundary"] == true)
                .context("missing user boundary part")?;
            assert_eq!(user_part["state"], "completed");
            assert_eq!(user_part["content"]["execution_phase"], "interrupted");
            assert_eq!(user_part["content"]["abort_reason"], "process_restart");

            let recovered = model
                .expect(RequestMatch::user_text("hold until the server crashes"))
                .reply(Reply::text("recovered after server restart"));
            let user = case.user().attach_session(sid).await?;
            let continued = user.continue_run(RunOptions::default()).await?;
            let result = continued.wait_settled().await?;
            result.assert_succeeded()?;
            result.assert_assistant_text("recovered after server restart")?;
            recovered.finished().await?;

            let parts_after: Value = http
                .get(&format!("/api/v1/sessions/{sid}/parts?limit=64"))
                .await?
                .require_success()?
                .json()?;
            let assistant_boundaries = parts_after["parts"]
                .as_array()
                .context("parts array")?
                .iter()
                .filter(|p| p["role"] == "assistant" && p["message_boundary"] == true)
                .count();
            ensure!(
                assistant_boundaries == 1,
                "abandoned attempt fabricated an extra assistant reply"
            );
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_stream_reconnect_refreshes_parts_with_unchanged_metadata_version() -> TestResult {
    fixture()
        .case_timeout(Duration::from_secs(90))
        .run(|case| async move {
            let prompt = "Keep streaming while the observer disconnects";
            let stream = case.model().expect(RequestMatch::user_text(prompt)).reply(
                Reply::text_chunks(["BEFORE_RECONNECT", "AFTER_RECONNECT"]).hold_after_chunks(1),
            );
            let user = case.user().new_session().await?;
            let sid = user.id();
            let run = user.send(prompt).await?;
            run.wait_text_contains("BEFORE_RECONNECT").await?;

            let http = case.http().await;
            let before: Value = http
                .get(&format!("/api/v1/sessions/{sid}/parts?limit=32"))
                .await?
                .require_success()?
                .json()?;
            let before_version = before["version"].as_i64().context("before version")?;
            let before_text = before["parts"]
                .as_array()
                .context("before parts")?
                .iter()
                .find(|p| p["role"] == "assistant" && p["kind"] == "text")
                .context("missing streaming assistant text part")?;
            assert_eq!(before_text["state"], "running");
            let text_part_id = before_text["part_id"].clone();
            ensure!(!text_part_id.is_null(), "missing part_id: {before_text}");
            let before_rev = before_text["revision"].as_i64().context("revision")?;

            stream.release();
            let settled = run.wait_settled().await?;
            settled.assert_succeeded()?;
            settled.assert_assistant_text("BEFORE_RECONNECTAFTER_RECONNECT")?;

            let after: Value = http
                .get(&format!("/api/v1/sessions/{sid}/parts?limit=32"))
                .await?
                .require_success()?
                .json()?;
            assert_eq!(
                after["version"].as_i64(),
                Some(before_version),
                "stream completion must keep metadata version unchanged"
            );
            let after_text = after["parts"]
                .as_array()
                .context("after parts")?
                .iter()
                .find(|p| p["part_id"] == text_part_id)
                .context("missing completed text part")?;
            assert_eq!(after_text["state"], "completed");
            ensure!(after_text["revision"].as_i64().unwrap_or(0) > before_rev);

            let req = http
                .request(
                    Method::GET,
                    &format!(
                        "/api/v1/sessions/{sid}/changes/stream?since_version={before_version}"
                    ),
                )?
                .header("accept", "text/event-stream");
            let resp = http.open_stream(req).await?;
            ensure!(resp.status().is_success());
            let (event, snapshot) = read_first_sse_event(resp, Duration::from_secs(5)).await?;
            assert_eq!(event.as_deref(), Some("session_snapshot"));
            assert_eq!(snapshot["version"].as_i64(), Some(before_version));
            let snap_text = snapshot["parts"]
                .as_array()
                .context("snapshot parts")?
                .iter()
                .find(|p| p["part_id"] == text_part_id)
                .context("snapshot missing updated text part")?;
            assert_eq!(snap_text["state"], after_text["state"]);
            assert_eq!(snap_text["revision"], after_text["revision"]);
            assert_eq!(snap_text["content"], after_text["content"]);
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn fork_freezes_inherited_stream_and_open_content_stream_finishes_cleanly() -> TestResult {
    fixture()
        .case_timeout(Duration::from_secs(90))
        .run(|case| async move {
            let held = case
                .model()
                .expect(RequestMatch::user_text("Keep the parent source open"))
                .reply(
                    Reply::text_chunks(["FROZEN_STREAM_PREFIX", "AFTER_FORK_BOUNDARY"])
                        .hold_after_chunks(1),
                );
            let parent = case.user().new_session().await?;
            let run = parent.send("Keep the parent source open").await?;
            run.wait_text_contains("FROZEN_STREAM_PREFIX").await?;

            let http = case.http().await;
            let branch_id = http
                .send_json(
                    Method::POST,
                    &format!("/api/v1/sessions/{}/fork", parent.id()),
                    &json!({}),
                )
                .await?
                .require_success()?
                .json::<Value>()?["session"]["id"]
                .as_i64()
                .context("branch id")?;
            let nested_id = http
                .send_json(
                    Method::POST,
                    &format!("/api/v1/sessions/{branch_id}/fork"),
                    &json!({}),
                )
                .await?
                .require_success()?
                .json::<Value>()?["session"]["id"]
                .as_i64()
                .context("nested id")?;

            // Both direct and nested forks must present a complete, finite view of
            // the inherited content resource while the parent is still streaming.
            for sid in [branch_id, nested_id] {
                let parts: Value = http
                    .get(&format!("/api/v1/sessions/{sid}/parts?limit=64"))
                    .await?
                    .require_success()?
                    .json()?;
                let text_part = parts["parts"]
                    .as_array()
                    .context("fork parts")?
                    .iter()
                    .find(|p| p["role"] == "assistant" && p["kind"] == "text")
                    .context("fork missing assistant text part")?;
                assert_eq!(
                    text_part["state"], "running",
                    "historical part fact remains frozen"
                );
                let resource_id = text_part["content"]["resources"]
                    .as_array()
                    .context("resources")?
                    .iter()
                    .find(|r| r["kind"] == "text")
                    .and_then(|r| r["resource_id"].as_str())
                    .context("text resource_id")?;
                let content_path = format!("/api/v1/sessions/{sid}/content/{resource_id}");
                let req = http
                    .request(
                        Method::GET,
                        &format!("{content_path}/stream?max_bytes=65536"),
                    )?
                    .header("accept", "text/event-stream");
                let resp = http.open_stream(req).await?;
                ensure!(resp.status().is_success());
                let events = read_sse_events_until_eof(resp, Duration::from_secs(5)).await?;
                ensure!(!events.is_empty(), "frozen stream had no initial page");
                ensure!(
                    events.iter().all(|(n, _)| n.as_deref() == Some("content")),
                    "unexpected event names: {events:?}"
                );
                let last = &events.last().unwrap().1;
                assert_eq!(last["resource"]["state"], "complete");
                assert_eq!(last["has_more"], false);
                let mut combined = String::new();
                for (_, page) in &events {
                    for chunk in page["chunks"].as_array().into_iter().flatten() {
                        if chunk["payload"]["type"] == "text"
                            && let Some(t) = chunk["payload"]["text"].as_str()
                        {
                            combined.push_str(t);
                        }
                    }
                }
                assert_eq!(combined, "FROZEN_STREAM_PREFIX");
                let snapshot: Value = http.get(&content_path).await?.require_success()?.json()?;
                assert_eq!(snapshot["resource"]["state"], "complete");
            }

            // Parent resource is still active until released; releasing updates parent only.
            let parent_parts: Value = http
                .get(&format!("/api/v1/sessions/{}/parts?limit=64", parent.id()))
                .await?
                .require_success()?
                .json()?;
            let parent_res = parent_parts["parts"]
                .as_array()
                .context("parent parts")?
                .iter()
                .find(|p| p["role"] == "assistant" && p["kind"] == "text")
                .and_then(|p| p["content"]["resources"].as_array())
                .and_then(|rs| rs.iter().find(|r| r["kind"] == "text"))
                .and_then(|r| r["resource_id"].as_str())
                .context("parent resource_id")?;
            let parent_content: Value = http
                .get(&format!(
                    "/api/v1/sessions/{}/content/{parent_res}",
                    parent.id()
                ))
                .await?
                .require_success()?
                .json()?;
            assert_eq!(parent_content["resource"]["state"], "active");

            held.release();
            run.wait_settled().await?.assert_succeeded()?;
            ensure!(
                parent
                    .assistant_text()
                    .await?
                    .contains("AFTER_FORK_BOUNDARY")
            );
            let branch = case.user().attach_session(branch_id).await?;
            assert_eq!(branch.assistant_text().await?, "FROZEN_STREAM_PREFIX");
            let nested = case.user().attach_session(nested_id).await?;
            assert_eq!(nested.assistant_text().await?, "FROZEN_STREAM_PREFIX");
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn paused_compaction_keeps_its_purpose_after_restart() -> TestResult {
    fixture()
        .case_timeout(Duration::from_secs(90))
        .run(|case| async move {
            let model = case.model();
            let seed = model
                .expect(RequestMatch::user_text("COMPACT_QUEUE_HISTORY"))
                .reply(Reply::text("Seed response"));
            let user = case.user().new_session().await?;
            let sid = user.id();
            let prompt = format!("COMPACT_QUEUE_HISTORY {}", "history detail ".repeat(150));
            user.send(&prompt)
                .await?
                .wait_settled()
                .await?
                .assert_succeeded()?;
            seed.finished().await?;

            let http = case.http().await;
            let user_ids = |parts: &Value| -> Vec<String> {
                parts["parts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|p| p["role"] == "user" && p["message_boundary"] == true)
                    .filter_map(|p| p["part_id"].as_str().map(str::to_owned))
                    .collect()
            };
            let parts_before: Value = http
                .get(&format!("/api/v1/sessions/{sid}/parts?limit=64"))
                .await?
                .require_success()?
                .json()?;
            let expected_user_ids = user_ids(&parts_before);

            http.send_json(
                Method::POST,
                &format!("/api/v1/sessions/{sid}/queue/pause"),
                &json!({"paused": true}),
            )
            .await?
            .require_success()?;

            let summary = model
                .expect(RequestMatch::new("queued compaction", |req| {
                    req.body.to_string().contains("COMPACT_QUEUE_HISTORY")
                }))
                .reply(Reply::text("QUEUED_COMPACT_SUMMARY: retain original task."));
            http.send_json(
                Method::POST,
                &format!("/api/v1/sessions/{sid}/compact"),
                &json!({}),
            )
            .await?
            .require_success()?;

            let paused_state: Value = http
                .get(&format!("/api/v1/sessions/{sid}/state"))
                .await?
                .require_success()?
                .json()?;
            assert_eq!(paused_state["queue_paused"], true);

            case.crash().await?;
            case.restart().await?;
            let http = case.http().await;
            let after_restart: Value = http
                .get(&format!("/api/v1/sessions/{sid}/state"))
                .await?
                .require_success()?
                .json()?;
            assert_eq!(after_restart["queue_paused"], true);

            http.send_json(
                Method::POST,
                &format!("/api/v1/sessions/{sid}/queue/pause"),
                &json!({"paused": false}),
            )
            .await?
            .require_success()?;
            summary.finished().await?;
            wait_session_idle(&http, sid, Duration::from_secs(20)).await?;

            let parts_after: Value = http
                .get(&format!("/api/v1/sessions/{sid}/parts?limit=64"))
                .await?
                .require_success()?
                .json()?;
            ensure!(
                parts_after["parts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|p| p["kind"] == "compaction" && p["content"]["outcome"] == "compacted"),
                "compaction outcome missing: {parts_after}"
            );
            assert_eq!(
                user_ids(&parts_after),
                expected_user_ids,
                "maintenance must not fabricate a new user message"
            );
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn length_limited_compaction_summary_is_rejected_without_committing_checkpoint() -> TestResult
{
    fixture()
        .case_timeout(Duration::from_secs(90))
        .run(|case| async move {
            let model = case.model();
            let seed = model
                .expect(RequestMatch::user_text("KEEP_UNCOMPACTED_CONTEXT"))
                .reply(Reply::text("Seeded response."));
            let user = case.user().new_session().await?;
            let sid = user.id();
            let prompt = format!("KEEP_UNCOMPACTED_CONTEXT {}", "detail ".repeat(120));
            user.send(&prompt)
                .await?
                .wait_settled()
                .await?
                .assert_succeeded()?;
            seed.finished().await?;

            let truncated_summary = model
                .expect(RequestMatch::new("length-limited compaction", |req| {
                    req.body.to_string().contains("KEEP_UNCOMPACTED_CONTEXT")
                }))
                .reply(
                    Reply::text("TRUNCATED_SUMMARY_MUST_NOT_COMMIT")
                        .incomplete("max_output_tokens"),
                );
            let http = case.http().await;
            http.send_json(
                Method::POST,
                &format!("/api/v1/sessions/{sid}/compact"),
                &json!({}),
            )
            .await?
            .require_success()?;
            truncated_summary.finished().await?;
            wait_session_idle(&http, sid, Duration::from_secs(20)).await?;

            let parts_after: Value = http
                .get(&format!("/api/v1/sessions/{sid}/parts?limit=64"))
                .await?
                .require_success()?
                .json()?;
            ensure!(
                !parts_after["parts"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|p| p["kind"] == "compaction" && p["content"]["outcome"] == "compacted"),
                "length-limited compaction must not commit a checkpoint: {parts_after}"
            );

            let followup = model
                .expect(RequestMatch::new("uncompacted follow-up", |req| {
                    let body = req.body.to_string();
                    body.contains("FOLLOW_UP_AFTER_REJECTED_COMPACT")
                        && body.contains("KEEP_UNCOMPACTED_CONTEXT")
                        && !body.contains("TRUNCATED_SUMMARY_MUST_NOT_COMMIT")
                }))
                .reply(Reply::text("Context preserved."));
            let settled = user
                .send("FOLLOW_UP_AFTER_REJECTED_COMPACT")
                .await?
                .wait_settled()
                .await?;
            settled.assert_succeeded()?;
            settled.assert_assistant_text("Context preserved.")?;
            followup.finished().await?;
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn nested_forks_continue_compact_use_tools_and_read_owning_workspace_after_restart()
-> TestResult {
    fixture()
        .case_timeout(Duration::from_secs(120))
        .configure_global(|config| config["sandbox"] = json!(false))
        .seed_file(
            "workspace/permission-fixture.txt",
            b"WRONG_SERVER_WORKSPACE".to_vec(),
        )
        .seed_file(
            "secondary-workspace/permission-fixture.txt",
            b"SECONDARY_SESSION_BYTES".to_vec(),
        )
        .run(|case| async move {
            let secondary = case.paths().root.join("secondary-workspace");
            let root = case.user().new_session_in(&secondary).await?;

            let model = case.model();
            let seed = model
                .expect(RequestMatch::user_text("ORIGINAL_HISTORY_MARKER"))
                .reply(Reply::text("Original response before branching"));
            let long_prompt = format!("ORIGINAL_HISTORY_MARKER {}", "history detail ".repeat(400));
            root.send(&long_prompt)
                .await?
                .wait_settled()
                .await?
                .assert_succeeded()?;
            seed.finished().await?;

            let http = case.http().await;
            let branch_id = http
                .send_json(
                    Method::POST,
                    &format!("/api/v1/sessions/{}/fork", root.id()),
                    &json!({}),
                )
                .await?
                .require_success()?
                .json::<Value>()?["session"]["id"]
                .as_i64()
                .context("branch id")?;
            let nested_id = http
                .send_json(
                    Method::POST,
                    &format!("/api/v1/sessions/{branch_id}/fork"),
                    &json!({}),
                )
                .await?
                .require_success()?
                .json::<Value>()?["session"]["id"]
                .as_i64()
                .context("nested id")?;
            let nested = case.user().attach_session(nested_id).await?;
            let branch = case.user().attach_session(branch_id).await?;

            // Nested fork continues without owning a user message of its own.
            let cont = model
                .expect(RequestMatch::new("continue nested fork", |req| {
                    req.body.to_string().contains("ORIGINAL_HISTORY_MARKER")
                }))
                .reply(Reply::text("CONTINUED_IN_FORK"));
            nested
                .continue_run(RunOptions::default())
                .await?
                .wait_settled()
                .await?
                .assert_succeeded()?;
            cont.finished().await?;
            ensure!(nested.assistant_text().await?.contains("CONTINUED_IN_FORK"));
            ensure!(!root.assistant_text().await?.contains("CONTINUED_IN_FORK"));

            // Nested fork compacts independently while root is busy; cancelling root leaves branch running.
            let root_held = model
                .expect(RequestMatch::user_text("ROOT_ONLY_LIVE_MESSAGE"))
                .reply(Reply::text("root-held").held());
            let root_run = root.send("ROOT_ONLY_LIVE_MESSAGE").await?;
            root_held.observed().await?;

            let compact = model
                .expect(RequestMatch::new("nested compaction", |req| {
                    let s = req.body.to_string();
                    s.contains("ORIGINAL_HISTORY_MARKER") && !s.contains("ROOT_ONLY_LIVE_MESSAGE")
                }))
                .reply(Reply::text("COMPACTED_NESTED_CONTEXT: independent branch."));
            http.send_json(
                Method::POST,
                &format!("/api/v1/sessions/{nested_id}/compact"),
                &json!({}),
            )
            .await?
            .require_success()?;
            compact.finished().await?;
            wait_session_idle(&http, nested_id, Duration::from_secs(20)).await?;

            let branch_held = model
                .expect(RequestMatch::user_text("BRANCH_ONLY_LIVE_MESSAGE"))
                .reply(Reply::text("branch-held").held());
            let branch_run = branch.send("BRANCH_ONLY_LIVE_MESSAGE").await?;
            branch_held.observed().await?;

            root_run.cancel().await?;
            root_run.wait_settled().await?.assert_cancelled()?;
            root_held.disconnected().await?;

            let branch_state: Value = http
                .get(&format!("/api/v1/sessions/{branch_id}/state"))
                .await?
                .require_success()?
                .json()?;
            assert_eq!(branch_state["session"]["state"]["kind"], "running");
            branch_run.cancel().await?;
            branch_run.wait_settled().await?.assert_cancelled()?;
            branch_held.disconnected().await?;

            // Nested fork reads from its owning secondary workspace (not server default) and uses compacted context.
            nested
                .client()
                .set_session_permission(
                    nested.id(),
                    serde_json::from_value(json!({
                        "path": {"workspace": "readwrite", "external": "readwrite"}
                    }))?,
                )
                .await?;
            let read_call = model
                .expect(RequestMatch::user_text("Read secondary fixture").check_fn())
                .check(|req| {
                    let s = req.body.to_string();
                    ensure!(s.contains("COMPACTED_NESTED_CONTEXT"));
                    ensure!(!s.contains("ORIGINAL_HISTORY_MARKER"));
                    ensure!(!s.contains("ROOT_ONLY_LIVE_MESSAGE"));
                    ensure!(!s.contains("BRANCH_ONLY_LIVE_MESSAGE"));
                    Ok(())
                })
                .reply(Reply::tool_call(
                    "call_nested_read",
                    "fs.read",
                    json!({"file_path": "permission-fixture.txt"}),
                ));
            let read_done = model
                .expect(RequestMatch::tool_output("call_nested_read"))
                .after(&read_call)
                .check_tool_output_contains("call_nested_read", "SECONDARY_SESSION_BYTES")
                .check(|req| {
                    ensure!(!req.body.to_string().contains("WRONG_SERVER_WORKSPACE"));
                    Ok(())
                })
                .reply(Reply::text("Nested secondary workspace read ok"));
            nested
                .send("Read secondary fixture")
                .await?
                .wait_settled()
                .await?
                .assert_succeeded()?;
            read_done.finished().await?;

            // After crash+restart, nested fork still carries its compacted context.
            case.crash().await?;
            case.restart().await?;
            let after_restart = model
                .expect(RequestMatch::user_text("Continue nested after restart"))
                .check(|req| {
                    let s = req.body.to_string();
                    ensure!(s.contains("COMPACTED_NESTED_CONTEXT"));
                    ensure!(!s.contains("ORIGINAL_HISTORY_MARKER"));
                    Ok(())
                })
                .reply(Reply::text("Nested branch resumed after restart"));
            let nested = case.user().attach_session(nested_id).await?;
            nested
                .send("Continue nested after restart")
                .await?
                .wait_settled()
                .await?
                .assert_succeeded()?;
            after_restart.finished().await?;
            Ok(())
        })
        .await
}

trait RequestMatchExt {
    fn check_fn(self) -> Self;
}
impl RequestMatchExt for RequestMatch {
    fn check_fn(self) -> Self {
        self
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_tools_wait_for_child_file_read_and_compact_without_redelivery() -> TestResult {
    fixture()
        .case_timeout(Duration::from_secs(120))
        .configure_global(|config| config["sandbox"] = json!(false))
        .seed_file(
            "workspace/permission-fixture.txt",
            b"WRONG_SERVER_WORKSPACE".to_vec(),
        )
        .seed_file(
            "agent-workspace/permission-fixture.txt",
            b"CHILD_OWNING_WORKSPACE_BYTES".to_vec(),
        )
        .run(|case| async move {
            let secondary = case.paths().root.join("agent-workspace");
            let parent = case.user().new_session_in(&secondary).await?;

            let model = case.model();
            let delegation = model
                .expect(RequestMatch::user_text("PARENT_PRIVATE_CONTEXT"))
                .reply(
                    Reply::tool_call(
                        "call_spawn_reader",
                        "agent.spawn",
                        json!({
                            "name": "reader",
                            "prompt": format!(
                                "CHILD_TASK_CONTEXT: Read permission-fixture.txt. {}",
                                "Preserve the delegated scope. ".repeat(80)
                            )
                        }),
                    )
                    .with_tool_call(
                        "call_wait_reader",
                        "agent.wait",
                        json!({"timeout_ms": 15000}),
                    ),
                );
            let child_read = model
                .expect(RequestMatch::new("child spawn prompt", |req| {
                    let s = req.body.to_string();
                    s.contains("CHILD_TASK_CONTEXT") && !s.contains("PARENT_PRIVATE_CONTEXT")
                }))
                .after(&delegation)
                .reply(Reply::tool_call(
                    "call_child_fs_read",
                    "fs.read",
                    json!({"file_path": "permission-fixture.txt"}),
                ));
            let child_answer = model
                .expect(RequestMatch::tool_output("call_child_fs_read"))
                .after(&child_read)
                .check_tool_output_contains("call_child_fs_read", "CHILD_OWNING_WORKSPACE_BYTES")
                .check(|req| {
                    ensure!(!req.body.to_string().contains("WRONG_SERVER_WORKSPACE"));
                    Ok(())
                })
                .reply(
                    Reply::text_chunks([
                        "CHILD_WAITING_FOR_TEST\n",
                        "CHILD_FINAL_RESULT: CHILD_OWNING_WORKSPACE_BYTES",
                    ])
                    .hold_after_chunks(1),
                );
            let parent_answer = model
                .expect(RequestMatch::tool_output("call_wait_reader"))
                .after(&child_answer)
                .check_tool_output_contains("call_wait_reader", "message")
                .check(|req| {
                    ensure!(
                        req.body
                            .to_string()
                            .contains("CHILD_FINAL_RESULT: CHILD_OWNING_WORKSPACE_BYTES"),
                        "parent request missing delivered child result: {}",
                        req.body
                    );
                    Ok(())
                })
                .reply(Reply::text("PARENT_RECEIVED_CHILD_RESULT"));

            let parent_run = parent
                .send("PARENT_PRIVATE_CONTEXT: delegate the file read and wait.")
                .await?;
            child_answer.observed().await?;

            // Discover child session via public session tree endpoint while child is held.
            let http = case.http().await;
            let tree: Value = http
                .get(&format!("/api/v1/sessions/tree/{}", parent.id()))
                .await?
                .require_success()?
                .json()?;
            let child_id = tree
                .as_array()
                .context("session tree entries")?
                .iter()
                .find(|s| s["parent_id"] == parent.id() && s["relation_kind"] == "subagent")
                .and_then(|s| s["id"].as_i64())
                .context("missing subagent child in session tree")?;

            child_answer.release();
            let settled = parent_run.wait_settled().await?;
            settled.assert_succeeded()?;
            settled.assert_assistant_text("PARENT_RECEIVED_CHILD_RESULT")?;
            parent_answer.finished().await?;

            let child_completed =
                wait_session_idle(&http, child_id, Duration::from_secs(20)).await?;
            assert_eq!(child_completed["session"]["agent_status"], "completed");

            let parent_parts_before: Value = http
                .get(&format!("/api/v1/sessions/{}/parts?limit=64", parent.id()))
                .await?
                .require_success()?
                .json()?;
            let compact = model
                .expect(RequestMatch::new("child compaction", |req| {
                    req.body.to_string().contains("CHILD_TASK_CONTEXT")
                }))
                .reply(Reply::text(
                    "COMPACTED_CHILD_CONTEXT: keep file read result.",
                ));
            http.send_json(
                Method::POST,
                &format!("/api/v1/sessions/{child_id}/compact"),
                &json!({}),
            )
            .await?
            .require_success()?;
            compact.finished().await?;
            let child_compacted =
                wait_session_idle(&http, child_id, Duration::from_secs(20)).await?;
            assert_eq!(
                child_compacted["execution"]["agent_status"],
                child_completed["execution"]["agent_status"]
            );
            assert_eq!(
                child_compacted["execution"]["agent_finished_at"],
                child_completed["execution"]["agent_finished_at"]
            );

            let parent_parts_after: Value = http
                .get(&format!("/api/v1/sessions/{}/parts?limit=64", parent.id()))
                .await?
                .require_success()?
                .json()?;
            assert_eq!(
                parent_parts_after["parts"], parent_parts_before["parts"],
                "child compaction must not redeliver or mutate parent transcript"
            );
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn crash_restores_queued_messages_in_order_without_the_sender() -> TestResult {
    fixture()
        .case_timeout(Duration::from_secs(90))
        .run(|case| async move {
            let model = case.model();
            let held = model
                .expect(RequestMatch::user_text("active before crash"))
                .reply(Reply::text("never-released").held());
            let user = case.user().new_session().await?;
            let sid = user.id();
            let _active = user.send("active before crash").await?;
            held.observed().await?;

            let _q1 = user.send("first queued prompt").await?;
            let _q2 = user.send("second queued prompt").await?;
            let http = case.http().await;
            let state: Value = http
                .get(&format!("/api/v1/sessions/{sid}/state"))
                .await?
                .require_success()?
                .json()?;
            assert_eq!(state["queued_messages"].as_array().map(Vec::len), Some(2));

            case.crash().await?;
            held.disconnected().await?;

            let first = model
                .expect(RequestMatch::user_text("first queued prompt"))
                .check(|req| {
                    ensure!(!req.body.to_string().contains("second queued prompt"));
                    Ok(())
                })
                .reply(Reply::text("first queued answer"));
            let second = model
                .expect(RequestMatch::user_text("second queued prompt"))
                .after(&first)
                .check(|req| {
                    let s = req.body.to_string();
                    let a = s
                        .find("first queued answer")
                        .context("missing first answer")?;
                    let b = s
                        .find("second queued prompt")
                        .context("missing second prompt")?;
                    ensure!(a < b, "FIFO order lost in queued continuation");
                    Ok(())
                })
                .reply(Reply::text("second queued answer"));

            // Startup recovery must automatically drain both queued messages in order
            // without any client reconnect, session read, or continue command.
            case.restart().await?;
            first.finished().await?;
            second.finished().await?;

            let http = case.http().await;
            let done = wait_session_idle(&http, sid, Duration::from_secs(20)).await?;
            assert_eq!(done["queued_messages"], json!([]));
            let user = case.user().attach_session(sid).await?;
            ensure!(
                user.assistant_text()
                    .await?
                    .contains("second queued answer")
            );
            Ok(())
        })
        .await
}

#[cfg(target_os = "linux")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn linux_user_service_manager_lifecycle_preserves_saved_definition() -> TestResult {
    use std::{net::TcpListener, os::unix::fs::PermissionsExt, path::Path, process::Stdio};

    const FAKE_SYSTEMCTL: &str = r#"#!/usr/bin/env python3
import json, os, shlex, signal, subprocess, sys, time
from pathlib import Path
root = Path(os.environ['AGENA_TEST_SERVICE_ROOT'])
args = sys.argv[1:]
assert args.pop(0) == '--user'
with (root / 'manager-calls.jsonl').open('a') as out:
    out.write(json.dumps(args) + '\n')
action = args[0]
pid_file = root / 'service.pid'
def running():
    if not pid_file.exists():
        return False
    pid = int(pid_file.read_text())
    try:
        return Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()[0] != 'Z'
    except FileNotFoundError:
        return False
def stop():
    if running():
        pid = int(pid_file.read_text())
        cmd = Path(f'/proc/{pid}/cmdline').read_bytes().split(b'\0')
        assert os.fsencode(root / 'data') in cmd
        os.kill(pid, signal.SIGINT)
        deadline = time.monotonic() + 10
        while running():
            assert time.monotonic() <= deadline, 'fixture server failed to stop'
            time.sleep(0.02)
    pid_file.unlink(missing_ok=True)
def start():
    if running():
        return
    unit = Path(os.environ['XDG_CONFIG_HOME']) / 'systemd/user' / args[-1]
    lines = unit.read_text().splitlines()
    cmd = shlex.split(next(l.removeprefix('ExecStart=') for l in lines if l.startswith('ExecStart=')))
    env = {k: v for k, v in os.environ.items() if not k.startswith('AGENA_')}
    for l in lines:
        if l.startswith('Environment='):
            for kv in shlex.split(l.removeprefix('Environment=')):
                k, v = kv.split('=', 1)
                env[k] = v
    with (root / 'service.log').open('ab') as out:
        proc = subprocess.Popen(cmd, env=env, stdin=subprocess.DEVNULL, stdout=out, stderr=out, start_new_session=True)
    pid_file.write_text(str(proc.pid))
if action == 'restart':
    stop(); start()
elif action == 'start' or (action == 'enable' and '--now' in args):
    start()
elif action == 'stop':
    stop()
elif action not in ('daemon-reload', 'enable', 'disable', 'reset-failed'):
    raise RuntimeError(f'unexpected action: {action}')
"#;

    let temp = tempfile::Builder::new()
        .prefix("agena-service-lifecycle-")
        .tempdir()?;
    let root = temp.path();
    let workspace = root.join("workspace");
    let fake_bin = root.join("bin");
    std::fs::create_dir_all(&workspace)?;
    std::fs::create_dir_all(&fake_bin)?;
    let systemctl = fake_bin.join("systemctl");
    std::fs::write(&systemctl, FAKE_SYSTEMCTL)?;
    std::fs::set_permissions(&systemctl, std::fs::Permissions::from_mode(0o755))?;

    let pick_port = || -> anyhow::Result<u16> {
        let l = TcpListener::bind(("127.0.0.1", 0))?;
        Ok(l.local_addr()?.port())
    };
    let port1 = pick_port()?;
    let password = "isolated-installed-service-password";
    let base_path = format!(
        "{}:{}",
        fake_bin.display(),
        std::env::var("PATH").unwrap_or_else(|_| "/usr/bin:/bin".into())
    );
    let xdg_config = root.join("config");

    let invoke = |args: &[String], extra_env: &[(&str, String)]| {
        let base_path = base_path.clone();
        let xdg_config = xdg_config.clone();
        let root = root.to_path_buf();
        let args = args.to_vec();
        let extra_env: Vec<(String, String)> = extra_env
            .iter()
            .map(|(k, v)| ((*k).to_owned(), v.clone()))
            .collect();
        async move {
            let mut cmd = tokio::process::Command::new(env!("CARGO_BIN_EXE_agena"));
            cmd.arg("--data-dir")
                .arg(root.join("data"))
                .arg("server")
                .args(&args)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            for (k, _) in std::env::vars() {
                if k.starts_with("AGENA_") {
                    cmd.env_remove(k);
                }
            }
            cmd.env("PATH", base_path)
                .env("XDG_CONFIG_HOME", xdg_config)
                .env("AGENA_TEST_SERVICE_ROOT", &root);
            for (k, v) in extra_env {
                cmd.env(k, v);
            }
            let out = tokio::time::timeout(Duration::from_secs(25), cmd.output())
                .await
                .context("server CLI timed out")??;
            let combined = format!(
                "{}{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            ensure!(
                out.status.success(),
                "agena server {:?} failed: {combined}",
                args
            );
            Ok::<String, anyhow::Error>(combined)
        }
    };

    let http = reqwest::Client::builder().no_proxy().build()?;
    let check_password = |port: u16, pw: &str, expected: u16| {
        let http = http.clone();
        let pw = pw.to_owned();
        async move {
            let resp = http
                .post(format!("http://127.0.0.1:{port}/auth/session"))
                .json(&json!({"password": pw}))
                .timeout(Duration::from_secs(5))
                .send()
                .await?;
            ensure!(
                resp.status().as_u16() == expected,
                "expected {expected}, got {}",
                resp.status()
            );
            Ok::<(), anyhow::Error>(())
        }
    };

    struct StopGuard<'a> {
        systemctl: &'a Path,
        root: &'a Path,
        xdg: &'a Path,
    }
    impl Drop for StopGuard<'_> {
        fn drop(&mut self) {
            let _ = std::process::Command::new(self.systemctl)
                .args(["--user", "stop", "fixture.service"])
                .env("AGENA_TEST_SERVICE_ROOT", self.root)
                .env("XDG_CONFIG_HOME", self.xdg)
                .status();
        }
    }
    let _guard = StopGuard {
        systemctl: &systemctl,
        root,
        xdg: &xdg_config,
    };

    let install_args = |port: u16, pw: &str| -> Vec<String> {
        vec![
            "install".into(),
            "--host".into(),
            "127.0.0.1".into(),
            "--port".into(),
            port.to_string(),
            "--workspace".into(),
            workspace.to_string_lossy().into_owned(),
            "--mcp-enabled".into(),
            "false".into(),
            "--password".into(),
            pw.into(),
        ]
    };

    // 1. Install + idempotent `start` ignoring ambient AGENA_* env overrides.
    invoke(&install_args(port1, password), &[]).await?;
    let record1: Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("data/run/server.json"))?)?;
    let unit_dir = xdg_config.join("systemd/user");
    let read_unit = || -> anyhow::Result<Vec<u8>> {
        let entries: Vec<_> = std::fs::read_dir(&unit_dir)?
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.starts_with("agena-server-") && n.ends_with(".service"))
            })
            .collect();
        ensure!(
            entries.len() == 1,
            "expected 1 unit file, found {entries:?}"
        );
        Ok(std::fs::read(&entries[0])?)
    };
    let unit1 = read_unit()?;
    let unit1_text = std::str::from_utf8(&unit1)?;
    ensure!(
        unit1_text.contains("OOMPolicy=continue\n"),
        "systemd unit must isolate child OOM kills from tearing down the server: {unit1_text}"
    );
    ensure!(
        unit1_text.contains("TimeoutStopSec=15s\n"),
        "systemd unit must bound stop timeout: {unit1_text}"
    );
    let calls_before = std::fs::read_to_string(root.join("manager-calls.jsonl"))?;

    for env_case in [
        vec![],
        vec![("AGENA_SERVER_PASSWORD", "unselected-shell-password".into())],
        vec![
            ("AGENA_SERVER_HOST", "0.0.0.0".into()),
            ("AGENA_SERVER_PORT", "1".into()),
        ],
        vec![("AGENA_MCP_ENABLED", "true".into())],
    ] {
        let out = invoke(&["start".into()], &env_case).await?;
        ensure!(out.contains("already running"), "{out}");
        ensure!(
            out.contains("installed Agena user service configuration"),
            "{out}"
        );
        let rec: Value =
            serde_json::from_str(&std::fs::read_to_string(root.join("data/run/server.json"))?)?;
        assert_eq!(rec, record1);
        assert_eq!(read_unit()?, unit1);
    }
    assert_eq!(
        std::fs::read_to_string(root.join("manager-calls.jsonl"))?,
        calls_before
    );
    check_password(port1, password, 200).await?;
    check_password(port1, "unselected-shell-password", 401).await?;

    // 2. Stop + start restarts stopped service without rewriting unit definition.
    invoke(&["stop".into()], &[]).await?;
    ensure!(!root.join("data/run/server.json").exists());
    let unused_port = pick_port()?;
    let out = invoke(
        &[
            "start".into(),
            "--password".into(),
            "unselected-explicit-password".into(),
            "--port".into(),
            unused_port.to_string(),
        ],
        &[],
    )
    .await?;
    ensure!(out.contains("Started installed Agena server"), "{out}");
    assert_eq!(read_unit()?, unit1);
    let record2: Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("data/run/server.json"))?)?;
    ensure!(record2["server_id"] != record1["server_id"]);
    assert_eq!(record2["url"], record1["url"]);
    check_password(port1, password, 200).await?;
    check_password(port1, "unselected-explicit-password", 401).await?;

    // 3. Re-install applies updated port & password to an already running service.
    let port2 = pick_port()?;
    let replacement = "isolated-replacement-service-password";
    invoke(&install_args(port2, replacement), &[]).await?;
    let record3: Value =
        serde_json::from_str(&std::fs::read_to_string(root.join("data/run/server.json"))?)?;
    ensure!(record3["server_id"] != record2["server_id"]);
    assert_eq!(record3["url"], format!("http://127.0.0.1:{port2}"));
    check_password(port2, replacement, 200).await?;
    check_password(port2, password, 401).await?;
    invoke(&["stop".into()], &[]).await?;
    Ok(())
}
