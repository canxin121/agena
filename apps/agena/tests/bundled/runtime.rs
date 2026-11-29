//! Behavioral coverage through the real server, provider HTTP and plugin host.
//! Model scripts choose actions; persisted output, session state and external
//! effects establish what the product actually did.

use std::{collections::BTreeMap, time::Duration};

use agena_api::{
    live::ToolDetailSection,
    resource::{ModelRef, RunOptions, UserInputReplyKind},
};
use agena_domain::{AgentStatus, RawOutput};
use agena_testkit::{ModelOptions, ModelRequest, Reply, RequestMatch, TestResult, UserSession};
use anyhow::{Context, Result, ensure};
use chrono::{Datelike, Timelike, Utc};
use serde_json::{Value, json};

use super::{allow_permissions, fixture};

pub(super) const CASES: &[(&str, fn() -> TestResult)] = &[
    (
        "agena.agent",
        agent_runs_messages_follows_up_and_cancels_a_real_child,
    ),
    (
        "agena.team",
        team_coordinates_members_tasks_messaging_and_survives_restart,
    ),
    (
        "agena.cron",
        cron_persists_edits_and_delivers_a_real_scheduled_wake,
    ),
    (
        "agena.plan",
        plan_requires_review_and_enforces_the_execution_gate,
    ),
    (
        "agena.session",
        session_tools_observe_and_mutate_the_actual_session,
    ),
    (
        "agena.interaction",
        interaction_persists_notifications_and_resolves_user_choices,
    ),
];

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tool_catalog_does_not_infer_capabilities_from_model_name() -> TestResult {
    const MODELS: [&str; 3] = ["fake-model", "fake-chat-model", "fake-readonly-model"];
    super::fixture_without_memory()
        .expect_plugin("agena.agent")
        .model_options(ModelOptions {
            models: MODELS.map(str::to_owned).into(),
            default_timeout: Duration::from_secs(30),
            ..Default::default()
        })
        .configure_global(|config| {
            let models =
                &mut config["providers"]["testkit"]["adapters"]["openai_responses"]["models"];
            let baseline = models[MODELS[0]].clone();
            for name in &MODELS[1..] {
                models[*name] = baseline.clone();
            }
        })
        .run(|case| async move {
            let model = case.model();
            let mut catalogs = Vec::new();
            for model_id in MODELS {
                let user = case.user().new_session().await?;
                allow_permissions(&user).await?;
                let discover = model
                    .expect(RequestMatch::user_text(model_id))
                    .check(move |request| {
                        ensure!(request.body["model"] == model_id);
                        Ok(())
                    })
                    .reply(Reply::function_call(
                        model_id,
                        "tools_list",
                        json!({"plugin":["agena.agent","agena.session"],"limit":50}),
                    ));
                let output = model
                    .expect(RequestMatch::tool_output(model_id))
                    .after(&discover)
                    .reply(Reply::text("Catalog received."));
                user.send_with(
                    model_id,
                    RunOptions {
                        model: Some(ModelRef {
                            provider_id: "testkit".into(),
                            adapter_id: Some("openai_responses".into()),
                            model_id: model_id.into(),
                        }),
                        ..Default::default()
                    },
                )
                .await?
                .wait_settled()
                .await?
                .assert_succeeded()?;
                let request = output.observed().await?;
                catalogs.push(
                    request
                        .tool_output_text(model_id)
                        .context("model received no tool catalog")?,
                );
            }
            let baseline = &catalogs[0];
            ensure!(baseline.contains("- agent.spawn ["));
            ensure!(baseline.contains("- session.rename ["));
            assert_eq!(catalogs[1], *baseline);
            assert_eq!(catalogs[2], *baseline);
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_search_locates_persisted_text_and_pages_around_a_match() -> TestResult {
    super::fixture_without_memory()
        .expect_plugin("agena.session")
        .run(|case| async move {
            let saved = case.user().new_session().await?;
            let caller = case.user().new_session().await?;
            allow_permissions(&caller).await?;
            let model = case.model();
            for (prompt, answer) in [
                (
                    "The München release uses code Indigo",
                    "Indigo is the agreed release label",
                ),
                ("Confirm the ticket assignment", "The ticket is assigned"),
            ] {
                model
                    .expect(RequestMatch::user_text(prompt))
                    .reply(Reply::text(answer));
                saved
                    .send(prompt)
                    .await?
                    .wait_settled()
                    .await?
                    .assert_succeeded()?;
            }
            let first = caller
                .call_tool("session.search", json!({"query":"iNDIGo", "limit":1}))
                .await?;
            first.assert_succeeded()?;
            ensure!(first.data()?["hits"][0]["session_id"] == saved.id());
            ensure!(first.data()?["hits"][0]["role"] == "assistant");
            let cursor = first.data()?["next_cursor"]
                .as_str()
                .context("first page cursor")?;
            let match_id = first.data()?["hits"][0]["entry_id"]
                .as_i64()
                .context("assistant match entry")?;
            let second = caller
                .call_tool(
                    "session.search",
                    json!({"query":"iNDIGo", "limit":1, "cursor":cursor}),
                )
                .await?;
            second.assert_succeeded()?;
            ensure!(second.data()?["hits"][0]["role"] == "user");
            let wrong_cursor = caller
                .call_tool(
                    "session.search",
                    json!({"query":"other phrase", "cursor":cursor}),
                )
                .await?;
            wrong_cursor.assert_failed()?;

            let located = caller
                .call_tool(
                    "session.read",
                    json!({"session_id":saved.id(), "entry_id":match_id, "limit":3}),
                )
                .await?;
            located.assert_succeeded()?;
            ensure!(located.data()?["entries"][0]["role"] == "user");
            ensure!(located.data()?["entries"][1]["entry_id"] == match_id);
            ensure!(located.data()?["entries"][2]["text"] == "Confirm the ticket assignment");
            let after = &located.data()?["after_entry_id"];
            let newer = caller
                .call_tool(
                    "session.read",
                    json!({"session_id":saved.id(), "entry_id":after, "direction":"after"}),
                )
                .await?;
            newer.assert_succeeded()?;
            ensure!(newer.data()?["entries"][0]["text"] == "The ticket is assigned");

            let foreign_dir = case.workspace().join("foreign-history-workspace");
            std::fs::create_dir(&foreign_dir)?;
            let foreign = case.user().new_session_in(&foreign_dir).await?;
            let denied = caller
                .call_tool("session.read", json!({"session_id":foreign.id()}))
                .await?;
            denied.assert_failed()?;
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_tools_observe_and_mutate_the_actual_session() -> TestResult {
    fixture()
        .expect_plugin("agena.session")
        .run(|case| async move {
            let user = case.user().new_session().await?;
            allow_permissions(&user).await?;
            let initial = user.call_tool("session.get", json!({})).await?;
            initial.assert_succeeded()?;
            ensure!(initial.data()?["session"]["id"] == user.id());
            ensure!(initial.data()?["session"]["is_subagent"] == false);

            let renamed = user
                .call_tool("session.rename", json!({"title": "runtime session proof"}))
                .await?;
            renamed.assert_succeeded()?;
            ensure!(renamed.data()?["session"]["title"] == "runtime session proof");
            ensure!(user.snapshot().await?.session.title == "runtime session proof");
            let reread = user.call_tool("session.get", json!({})).await?;
            reread.assert_succeeded()?;
            ensure!(reread.data()?["session"]["title"] == "runtime session proof");

            let environment = user.call_tool("session.environment", json!({})).await?;
            environment.assert_succeeded()?;
            ensure!(
                environment.data()?["workspace_root"]
                    == case.workspace().to_string_lossy().as_ref()
            );
            ensure!(
                environment.data()?["os"]
                    .as_str()
                    .is_some_and(|value| !value.is_empty())
            );
            ensure!(
                environment.data()?["arch"]
                    .as_str()
                    .is_some_and(|value| !value.is_empty())
            );
            ensure!(
                environment.data()?["tool_catalog"]["count"]
                    .as_u64()
                    .is_some_and(|count| count > 0),
                "environment omitted the real tool catalog: {}",
                environment.data()?
            );

            let executables = user
                .call_tool(
                    "session.executables",
                    json!({
                        "names": ["git"], "refresh": true, "probe_versions": false
                    }),
                )
                .await?;
            executables.assert_succeeded()?;
            let tools = executables.data()?["tools"]
                .as_array()
                .context("executable inventory")?;
            ensure!(tools.len() == 1 && tools[0]["name"] == "git");
            ensure!(tools[0]["available"].is_boolean());
            if tools[0]["available"] == true {
                ensure!(
                    tools[0]["executable"]
                        .as_str()
                        .is_some_and(|path| !path.is_empty())
                );
            }
            let unknown = user
                .call_tool(
                    "session.executables",
                    json!({"names": ["agena-not-a-catalog-cli"]}),
                )
                .await?;
            unknown.assert_failed()?;

            let selection = user.call_tool("session.model", json!({})).await?;
            selection.assert_succeeded()?;
            ensure!(selection.data()?["session_id"] == user.id());
            ensure!(selection.data()?["model_provider_id"] == "testkit");
            ensure!(selection.data()?["model_adapter_id"] == "openai_responses");
            ensure!(selection.data()?["model_id"] == "fake-model");

            let tokens = user.call_tool("session.tokens", json!({})).await?;
            tokens.assert_succeeded()?;
            ensure!(tokens.data()?["session_id"] == user.id());
            ensure!(tokens.data()?["current_tokens"].as_u64().is_some());
            ensure!(tokens.data()?["reserved_tokens"].as_u64().is_some());
            if let (Some(remaining), Some(limit)) = (
                tokens.data()?["remaining_tokens"].as_u64(),
                tokens.data()?["limit_tokens"].as_u64(),
            ) {
                ensure!(remaining <= limit);
            }
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn interaction_persists_notifications_and_resolves_user_choices() -> TestResult {
    fixture()
        .expect_plugin("agena.interaction")
        .run(|case| async move {
            let user = case.user().new_session().await?;
            allow_permissions(&user).await?;
            let notice = user
                .call_tool(
                    "interaction.notify",
                    json!({
                        "title": "Fixture notification",
                        "body_markdown": "**runtime-notice-proof**",
                        "level": "warning"
                    }),
                )
                .await?;
            notice.assert_succeeded()?;
            ensure!(notice.data()?["title"] == "Fixture notification");
            ensure!(notice.data()?["body_markdown"] == "**runtime-notice-proof**");
            ensure!(notice.data()?["level"] == "warning");
            ensure!(notice.data()?["metadata"]["agena.effect"] == "notification");
            ensure!(
                user.snapshot()
                    .await?
                    .session
                    .state
                    .pending_interactive_requests()
                    .is_empty()
            );

            let input = json!({
                "title": "Choose the fixture value",
                "questions": [{
                    "header": "Color",
                    "question": "Which color should the fixture record?",
                    "options": [
                        {"label": "Blue", "description": "Record blue"},
                        {"label": "Green", "description": "Record green"}
                    ],
                    "multiple": false
                }]
            });
            let asking = user.start_tool("interaction.ask", input.clone()).await?;
            let pending = asking.run().wait_user_input().await?;
            ensure!(serde_json::to_string(&pending.request)?.contains("Which color"));
            ensure!(pending.session_id() == user.id());
            pending.mark_presented().await?;
            pending
                .answer(BTreeMap::from([("0".to_owned(), vec!["Green".to_owned()])]))
                .await?;
            let answered = asking.wait_settled().await?;
            answered.assert_succeeded()?;
            ensure!(answered.data()?["answers"]["0"] == json!(["Green"]));
            ensure!(
                user.snapshot()
                    .await?
                    .session
                    .state
                    .pending_interactive_requests()
                    .is_empty()
            );

            let asking = user.start_tool("interaction.ask", input).await?;
            let pending = asking.run().wait_user_input().await?;
            pending
                .reply_user_input(
                    UserInputReplyKind::Cancel,
                    BTreeMap::new(),
                    Some("fixture declined".to_owned()),
                )
                .await?;
            let cancelled = asking.wait_settled().await?;
            cancelled.assert_failed()?;
            ensure!(
                user.snapshot()
                    .await?
                    .session
                    .state
                    .pending_interactive_requests()
                    .is_empty()
            );
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn plan_requires_review_and_enforces_the_execution_gate() -> TestResult {
    super::fixture_without_memory()
    .configure_global(|config| {
        config["sandbox"] = json!(false);
        config["profiles"]["plan-research"] = json!({"extends": "explore"});
    })
    .expect_plugin("agena.plan").run(|case| async move {
        let user = case.user().new_session().await?;
        allow_permissions(&user).await?;
        let empty = user.call_tool("plan.get", json!({"view": "full"})).await?;
        empty.assert_succeeded()?;
        ensure!(empty.data()?["plan"].is_null());

        // The default trusted setting must reject bypassing review even when
        // ordinary tool/path permission has been explicitly granted.
        let bypass = user.call_tool("plan.set", json!({
            "objective": "unreviewed plan", "request_approval": false, "autorun": false
        })).await?;
        bypass.assert_failed()?;
        let saved = user.call_tool("plan.set", json!({
            "title": "Runtime plan",
            "objective": "Write and verify one local fixture",
            "document_markdown": "Create plan-proof.txt after approval.",
            "autorun": false,
            "steps": [{"title": "Write fixture", "checks": [{"text": "File content matches"}]}]
        })).await?;
        saved.assert_succeeded()?;
        let plan = &saved.data()?["plan"];
        ensure!(plan["phase"] == "planning" && plan["autorun"] == false);
        let revision = plan["revision"].as_str().context("saved plan revision")?.to_owned();

        let edited = user.call_tool("plan.edit", json!({
            "expected_revision": revision, "step": 1, "status": "in_progress", "note": "Ready to execute"
        })).await?;
        edited.assert_succeeded()?;
        ensure!(edited.data()?["plan"]["steps"][0]["status"] == "in_progress");
        let conflict = user.call_tool("plan.edit", json!({
            "expected_revision": revision, "step": 1, "status": "completed"
        })).await?;
        conflict.assert_failed()?;
        let persisted = user.call_tool("plan.get", json!({"view": "full"})).await?;
        persisted.assert_succeeded()?;
        ensure!(persisted.data()?["plan"]["revision"] == edited.data()?["plan"]["revision"]);
        ensure!(persisted.data()?["plan"]["steps"][0]["status"] == "in_progress");

        let write = json!({"path": "plan-proof.txt", "content": "approved-plan-side-effect"});
        let blocked = user.call_tool("fs.write", write.clone()).await?;
        blocked.assert_failed()?;
        ensure!(!case.workspace().join("plan-proof.txt").exists(), "planning gate allowed a write");
        let blocked_delegate = user.call_tool("agent.spawn", json!({
            "name":"writable_child", "profile":"worker", "prompt":"Write plan-proof.txt"
        })).await?;
        blocked_delegate.assert_failed()?;
        ensure!(blocked_delegate.output.to_string().contains("still in planning"));

        let model = case.model();
        let research = model
            .expect(RequestMatch::user_text("plan-readonly-research-probe"))
            .reply(Reply::text("plan-readonly-research-finished").held());
        model.expect(RequestMatch::new("planning receives research", |request| {
            request.body.to_string().contains("plan-readonly-research-finished")
        })).after(&research).reply(Reply::text("received-planning-research"));
        let delegated = user.call_tool("agent.spawn", json!({
            "name":"plan_research", "profile":"plan-research", "prompt":"plan-readonly-research-probe"
        })).await?;
        delegated.assert_succeeded()?;
        ensure!(delegated.data()?["profile"] == "plan-research");
        research.observed().await?;
        research.release();
        user.wait_text_contains("received-planning-research").await?;

        let review = user.start_tool("plan.review", json!({})).await?;
        let pending = review.run().wait_user_input().await?;
        ensure!(serde_json::to_string(&pending.request)?.contains("Approve"));
        pending.answer(BTreeMap::from([("0".to_owned(), vec!["Approve with autorun off".to_owned()])])).await?;
        let approved = review.wait_settled().await?;
        approved.assert_succeeded()?;
        ensure!(approved.data()?["phase"] == "active");
        let projection = user.client().session_plan(user.id(), true).await?;
        let plan = projection.payload.context("public session plan projection")?;
        ensure!(plan["plan"]["phase"] == "active" && plan["plan"]["autorun"] == false,
            "review was not projected to public session state: {plan}");

        user.call_tool("fs.write", write).await?.assert_succeeded()?;
        ensure!(tokio::fs::read_to_string(case.workspace().join("plan-proof.txt")).await? == "approved-plan-side-effect");
        let checked = user.call_tool("plan.edit", json!({"step": 1, "check": 1, "status": "completed"})).await?;
        checked.assert_succeeded()?;
        ensure!(checked.data()?["plan"]["steps"][0]["checks"][0]["status"] == "completed");
        let completed = user.call_tool("plan.phase", json!({
            "phase": "completed", "summary": "Verified the actual file"
        })).await?;
        completed.assert_succeeded()?;
        ensure!(completed.data()?["plan"]["phase"] == "completed");

        let cleared = user.call_tool("plan.clear", json!({})).await?;
        cleared.assert_succeeded()?;
        ensure!(cleared.data()?["cleared"] == true);
        let empty = user.call_tool("plan.get", json!({"view": "full"})).await?;
        empty.assert_succeeded()?;
        ensure!(empty.data()?["plan"].is_null());
        Ok(())
    }).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cron_persists_edits_and_delivers_a_real_scheduled_wake() -> TestResult {
    super::fixture_without_memory().expect_plugin("agena.cron").run(|case| async move {
        let user = case.user().new_session().await?;
        allow_permissions(&user).await?;
        let created = user.call_tool("cron.create", json!({
            "expression": "0 0 0 1 1 *", "timezone": "UTC",
            "prompt": "dormant cron fixture", "max_age_days": 7
        })).await?;
        created.assert_succeeded()?;
        let id = created.data()?["id"].as_str().context("created cron id")?.to_owned();
        let listed = user.call_tool("cron.list", json!({})).await?;
        listed.assert_succeeded()?;
        let jobs = listed.data()?["jobs"].as_array().context("cron jobs")?;
        ensure!(jobs.len() == 1 && jobs[0]["id"] == id && jobs[0]["timezone"] == "UTC");

        let paused = user.call_tool("cron.pause", json!({"id": id})).await?;
        paused.assert_succeeded()?;
        ensure!(paused.data()?["job"]["paused"] == true);
        let updated = user.call_tool("cron.update", json!({
            "id": id, "prompt": "runtime-cron-delivery-proof",
            "misfire_policy": "run_once_now",
            "retry_policy": {"max_attempts": 2, "initial_delay_seconds": 1, "max_delay_seconds": 2, "multiplier": 2}
        })).await?;
        updated.assert_succeeded()?;
        ensure!(updated.data()?["job"]["prompt"] == "runtime-cron-delivery-proof");
        ensure!(updated.data()?["job"]["retry_max_attempts"] == 2);
        ensure!(updated.data()?["job"]["paused"] == true);
        let history = user.call_tool("cron.history", json!({"id": id, "limit": 10})).await?;
        history.assert_succeeded()?;
        ensure!(history.data()?["entries"].as_array().context("cron history")?.is_empty());

        let other = case.user().new_session().await?;
        allow_permissions(&other).await?;
        let isolated = other.call_tool("cron.list", json!({})).await?;
        isolated.assert_succeeded()?;
        ensure!(isolated.data()?["jobs"].as_array().context("isolated cron jobs")?.is_empty());

        let http = case.http().await;
        let schedules = format!("/api/v1/sessions/{}/schedules", user.id());
        let rows: Vec<Value> = http.get(&schedules).await?.require_success()?.json()?;
        ensure!(rows.len() == 1 && rows[0]["id"] == id && rows[0]["paused"] == true);
        let wrong_owner = format!("/api/v1/sessions/{}/schedules/{id}", other.id());
        assert_eq!(
            http.send_json(reqwest::Method::PATCH, &wrong_owner, &json!({"paused": false})).await?.status,
            reqwest::StatusCode::NOT_FOUND
        );
        let resumed_through_api: Value = http.send_json(reqwest::Method::PATCH, &format!("{schedules}/{id}"), &json!({"paused": false}))
            .await?.require_success()?.json()?;
        ensure!(resumed_through_api["paused"] == false);

        let resumed = user.call_tool("cron.resume", json!({"id": id})).await?;
        resumed.assert_succeeded()?;
        ensure!(resumed.data()?["job"]["paused"] == false);

        // A real deadline, awaited via the provider request, not a fixed sleep.
        // Restrict this matcher to delivered system messages: update arguments
        // and tool output also contain the marker and must not impersonate a wake.
        let wake = case.model().expect(RequestMatch::new("cron delivery reaches the model", |request| {
            input_role_contains(request, "runtime-cron-delivery-proof")
        })).reply(Reply::text("runtime-cron-fired-complete")).with_timeout(Duration::from_secs(45));
        let at = Utc::now() + chrono::Duration::seconds(10);
        let expression = format!("{} {} {} {} {} *", at.second(), at.minute(), at.hour(), at.day(), at.month());
        let armed = user.call_tool("cron.update", json!({"id": id, "expression": expression})).await?;
        armed.assert_succeeded()?;
        ensure!(armed.data()?["job"]["next_fire_at"].as_str().is_some());
        wake.observed().await?;
        wake.finished().await?;
        user.wait_text_contains("runtime-cron-fired-complete").await?;

        let history = user.call_tool("cron.history", json!({"id": id, "limit": 10})).await?;
        history.assert_succeeded()?;
        let entries = history.data()?["entries"].as_array().context("fired cron history")?;
        ensure!(entries.len() == 1, "expected one real scheduled delivery: {entries:?}");
        ensure!(entries[0]["job_id"] == id && entries[0]["status"] == "submitted");
        ensure!(entries[0]["session_id"] == user.id());
        ensure!(entries[0]["delivery_key"].as_str().is_some_and(|key| !key.is_empty()));
        ensure!(user.parts().await?.iter().any(|part| part.kind == "system_notification"
            && part.content.to_string().contains("runtime-cron-delivery-proof")));

        user.call_tool("cron.pause", json!({"id": id})).await?.assert_succeeded()?;
        let deleted = user.call_tool("cron.delete", json!({"id": id})).await?;
        deleted.assert_succeeded()?;
        ensure!(deleted.data()?["removed"] == true);
        let empty = user.call_tool("cron.list", json!({})).await?;
        empty.assert_succeeded()?;
        ensure!(empty.data()?["jobs"].as_array().context("remaining cron jobs")?.is_empty());
        Ok(())
    }).await
}

fn input_role_contains(request: &ModelRequest, marker: &str) -> bool {
    request
        .body
        .get("input")
        .and_then(Value::as_array)
        .is_some_and(|items| {
            items.iter().any(|item| {
                matches!(
                    item.get("role").and_then(Value::as_str),
                    Some("system" | "developer")
                ) && item.to_string().contains(marker)
            })
        })
}

fn model_tool_succeeded(request: &ModelRequest, call_id: &str) -> Result<()> {
    let text = request
        .tool_output_text(call_id)
        .with_context(|| format!("missing tool output {call_id}"))?;
    let envelope: Value = serde_json::from_str(&text)?;
    ensure!(
        envelope["phase"] == "succeeded",
        "tool {call_id} failed: {envelope}"
    );
    Ok(())
}

// Read the product's structured payload, never parse a model preview as raw
// data. These fixtures intentionally have compact payloads with no field refs.
async fn raw_tool_payload(user: &UserSession, tool: &str) -> Result<Value> {
    let part = user
        .parts()
        .await?
        .into_iter()
        .rev()
        .find(|part| {
            part.kind == "tool_call"
                && part
                    .content
                    .get("tool_api_call")
                    .and_then(|call| {
                        serde_json::from_value::<agena_domain::ToolApiCall>(call.clone()).ok()
                    })
                    .map(|call| Value::from(call.arguments))
                    .is_some_and(|arguments| {
                        arguments.get("tool").and_then(Value::as_str) == Some(tool)
                    })
        })
        .with_context(|| format!("missing persisted {tool} part"))?;
    let detail = user
        .client()
        .session_tool_detail(user.id(), part.part_id, ToolDetailSection::Output)
        .await?;
    let raw: Option<RawOutput> = serde_json::from_value(detail.value)?;
    let raw = raw.with_context(|| format!("missing {tool} raw output"))?;
    ensure!(
        raw.fields.is_empty(),
        "compact {tool} fixture unexpectedly has referenced fields"
    );
    raw.payload
        .with_context(|| format!("missing {tool} payload"))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_runs_messages_follows_up_and_cancels_a_real_child() -> TestResult {
    super::fixture_without_memory()
        .expect_plugin("agena.agent")
        .run(|case| async move {
            let user = case.user().new_session().await?;
            allow_permissions(&user).await?;
            let model = case.model();
            let first = model
                .expect(RequestMatch::user_text("runtime-agent-parent-start"))
                .reply(Reply::tool_call(
                    "call_agent_spawn",
                    "agent.spawn",
                    json!({
                        "name": "worker", "prompt": "runtime-agent-child-start", "timeout_ms": 60000
                    }),
                ));
            let child_first = model
                .expect(RequestMatch::user_text("runtime-agent-child-start"))
                .reply(Reply::tool_call(
                    "call_child_wait",
                    "agent.wait",
                    json!({"timeout_ms": 30000}),
                ));
            let send_message = model
                .expect(RequestMatch::tool_output("call_agent_spawn"))
                .after(&first)
                .check(|request| model_tool_succeeded(request, "call_agent_spawn"))
                .reply(
                    Reply::tool_call(
                        "call_agent_message",
                        "agent.message",
                        json!({
                            "target": "worker", "message": "runtime-agent-message-proof"
                        }),
                    )
                    .held(),
                );
            let child_complete = model
                .expect(RequestMatch::tool_output("call_child_wait"))
                .after(&child_first)
                .check(|request| {
                    model_tool_succeeded(request, "call_child_wait")?;
                    ensure!(
                        request
                            .body
                            .to_string()
                            .contains("runtime-agent-message-proof")
                    );
                    Ok(())
                })
                .reply(Reply::text("runtime-agent-child-result").held());
            let wait_help = model
                .expect(RequestMatch::tool_output("call_agent_message"))
                .after(&send_message)
                .check(|request| model_tool_succeeded(request, "call_agent_message"))
                .reply(Reply::function_call(
                    "call_agent_wait_help",
                    "tools_help",
                    json!({"tool":"agent.wait"}),
                ));
            let parent_wait = model
                .expect(RequestMatch::tool_output("call_agent_wait_help"))
                .after(&wait_help)
                .reply(Reply::function_call(
                    "call_parent_wait",
                    "tools_call",
                    json!({"tool":"agent.wait","input":{"timeout_ms":30000}}),
                ));
            let followup = model
                .expect(RequestMatch::tool_output("call_parent_wait"))
                .after(&parent_wait)
                .check(|request| {
                    model_tool_succeeded(request, "call_parent_wait")?;
                    ensure!(
                        request
                            .body
                            .to_string()
                            .contains("runtime-agent-child-result")
                    );
                    Ok(())
                })
                .reply(Reply::tool_call(
                    "call_agent_followup",
                    "agent.followup",
                    json!({
                        "target": "worker", "message": "runtime-agent-followup-start"
                    }),
                ));
            let child_followup = model
                .expect(RequestMatch::user_text("runtime-agent-followup-start"))
                .reply(Reply::text("cancelled-child-must-not-complete").held());
            let cancel = model
                .expect(RequestMatch::tool_output("call_agent_followup"))
                .after(&followup)
                .check(|request| model_tool_succeeded(request, "call_agent_followup"))
                .reply(
                    Reply::tool_call(
                        "call_agent_cancel",
                        "agent.cancel",
                        json!({"target": "worker"}),
                    )
                    .held(),
                );
            let drain = model
                .expect(RequestMatch::tool_output("call_agent_cancel"))
                .after(&cancel)
                .check(|request| model_tool_succeeded(request, "call_agent_cancel"))
                .reply(
                    Reply::tool_call("call_agent_drain", "agent.wait", json!({"timeout_ms": 1}))
                        .held(),
                );
            model
                .expect(RequestMatch::tool_output("call_agent_drain"))
                .after(&drain)
                .check(|request| model_tool_succeeded(request, "call_agent_drain"))
                .reply(Reply::text("runtime-agent-parent-complete"));

            let run = user.send("runtime-agent-parent-start").await?;
            send_message.observed().await?;
            let spawned = raw_tool_payload(&user, "agent.spawn").await?;
            ensure!(spawned["name"] == "worker" && spawned["status"] == "running");
            let child_id = spawned["agent_id"]
                .as_i64()
                .context("spawned child session id")?;
            let child = case.user().attach_session(child_id).await?;
            child_first.observed().await?;
            send_message.release();
            child_complete.observed().await?;
            ensure!(raw_tool_payload(&child, "agent.wait").await?["reason"] == "message");
            parent_wait.finished().await?;
            ensure!(raw_tool_payload(&user, "agent.message").await?["accepted"] == true);
            // Tool discovery can add a model round between the scripted reply
            // and the wait itself. Release the child after the wait is admitted.
            tokio::time::timeout(Duration::from_secs(15), async {
                loop {
                    if user.parts().await?.iter().any(|part| {
                        part.kind == "tool_call"
                            && part.state == "running"
                            && matches!(
                                part.content["name"].as_str(),
                                Some("agent.wait" | "agena.agent.wait")
                            )
                    }) {
                        return Ok::<_, anyhow::Error>(());
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .context("parent agent.wait was not admitted")??;
            child_complete.release();
            child_followup.observed().await?;
            cancel.observed().await?;
            ensure!(raw_tool_payload(&user, "agent.wait").await?["reason"] == "message");
            ensure!(raw_tool_payload(&user, "agent.followup").await?["status"] == "running");
            cancel.release();
            drain.observed().await?;
            let cancelled = raw_tool_payload(&user, "agent.cancel").await?;
            ensure!(cancelled["accepted"] == true && cancelled["state"] == "cancelled");
            child_followup.disconnected().await?;
            let state = child
                .wait_state("cancelled child is durably published", |state| {
                    state.session.agent_status == Some(AgentStatus::Cancelled)
                })
                .await?;
            ensure!(state.session.parent_id == Some(user.id()) && state.session.is_subagent);
            ensure!(state.session.agent_name.as_deref() == Some("worker"));
            // finish_agent commits status and parent delivery together. Consume the
            // committed cancellation notice before the parent chooses to finish.
            drain.release();
            let result = run.wait_settled().await?;
            result.assert_succeeded()?;
            result.assert_assistant_text("runtime-agent-parent-complete")?;
            let drained = raw_tool_payload(&user, "agent.wait").await?;
            ensure!(matches!(
                drained["reason"].as_str(),
                Some("message" | "timeout")
            ));
            let child_text = child.assistant_text().await?;
            ensure!(child_text.contains("runtime-agent-child-result"));
            ensure!(!child_text.contains("cancelled-child-must-not-complete"));
            let parent_parts = user.parts().await?;
            let linked_parts = parent_parts
                .iter()
                .filter(|part| {
                    part.presentation.as_ref().is_some_and(|view| {
                        view.blocks.iter().any(|block| {
                            matches!(block, agena_domain::ViewBlock::AgentSession {
                        session_id, ..
                    } if *session_id == child_id)
                        })
                    })
                })
                .count();
            ensure!(
                linked_parts == 2,
                "spawn and followup should link to the same child conversation"
            );
            // Operation ids in persisted system notifications are strings,
            // even when the originating session id is numeric. Compare the
            // wire value's actual type instead of comparing JSON String to
            // an i64 (which would silently return false for valid notices).
            let child_operation_id = child_id.to_string();
            for status in ["completed", "cancelled"] {
                ensure!(
                    parent_parts
                        .iter()
                        .any(|part| part.kind == "system_notification"
                            && part.content["operation_kind"] == "task"
                            && part.content["operation_id"].as_str()
                                == Some(child_operation_id.as_str())
                            && part.content["status"] == status),
                    "parent did not durably consume the child's {status} notification"
                );
            }
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn team_coordinates_members_tasks_messaging_and_survives_restart() -> TestResult {
    super::fixture_without_memory()
        .env("AGENA_SANDBOX", "disabled")
        .expect_plugin("agena.team")
        .run(|case| async move {
            let user = case.user().new_session().await?;
            allow_permissions(&user).await?;
            let model = case.model();

            let lead_create = model
                .expect(RequestMatch::user_text("runtime-team-lead-start"))
                .reply(Reply::tool_call(
                    "call_team_create",
                    "team.create",
                    json!({
                        "name": "release-squad",
                        "goal": "Audit and patch the release candidate",
                        "tasks": [
                            {
                                "title": "Audit API surface",
                                "description": "Inspect public API routes"
                            },
                            {
                                "title": "Patch API issues",
                                "description": "Apply fixes found during audit",
                                "blocked_by": ["t1"]
                            }
                        ]
                    }),
                ));

            let lead_spawn_researcher = model
                .expect(RequestMatch::tool_output("call_team_create"))
                .after(&lead_create)
                .check(|request| model_tool_succeeded(request, "call_team_create"))
                .reply(Reply::tool_call(
                    "call_team_spawn_researcher",
                    "team.spawn",
                    json!({
                        "name": "researcher",
                        "profile": "explore",
                        "specialty": "codebase",
                        "task_id": "t1",
                        "prompt": "runtime-team-researcher-start",
                        "timeout_ms": 60000
                    }),
                ));

            let researcher_wait = model
                .expect(RequestMatch::user_text("runtime-team-researcher-start"))
                .reply(Reply::tool_call(
                    "call_res_wait",
                    "team.wait",
                    json!({"timeout_ms": 30000}),
                ));

            let researcher_complete_t1 = model
                .expect(RequestMatch::tool_output("call_res_wait"))
                .after(&researcher_wait)
                .check(|request| {
                    model_tool_succeeded(request, "call_res_wait")?;
                    ensure!(
                        request.body.to_string().contains("ready-for-t1-findings"),
                        "researcher did not receive peer message from implementer"
                    );
                    Ok(())
                })
                .reply(Reply::tool_call(
                    "call_res_complete_t1",
                    "team.task_update",
                    json!({
                        "task_id": "t1",
                        "status": "completed",
                        "result_summary": "API audit clean"
                    }),
                ));

            let researcher_message_peer = model
                .expect(RequestMatch::tool_output("call_res_complete_t1"))
                .after(&researcher_complete_t1)
                .check(|request| model_tool_succeeded(request, "call_res_complete_t1"))
                .reply(Reply::tool_call(
                    "call_res_message_imp",
                    "team.message",
                    json!({
                        "to": "implementer",
                        "message": "t1-findings-ready"
                    }),
                ));

            model
                .expect(RequestMatch::tool_output("call_res_message_imp"))
                .after(&researcher_message_peer)
                .check(|request| model_tool_succeeded(request, "call_res_message_imp"))
                .reply(Reply::text("researcher-finished"));

            let lead_spawn_implementer = model
                .expect(RequestMatch::tool_output("call_team_spawn_researcher"))
                .after(&lead_spawn_researcher)
                .check(|request| model_tool_succeeded(request, "call_team_spawn_researcher"))
                .reply(Reply::tool_call(
                    "call_team_spawn_implementer",
                    "team.spawn",
                    json!({
                        "name": "implementer",
                        "profile": "worker",
                        "specialty": "backend",
                        "prompt": "runtime-team-implementer-start",
                        "timeout_ms": 60000
                    }),
                ));

            let imp_try_blocked = model
                .expect(RequestMatch::user_text("runtime-team-implementer-start"))
                .reply(Reply::tool_call(
                    "call_imp_blocked",
                    "team.task_claim",
                    json!({"task_id": "t2"}),
                ));

            let imp_try_lead_only = model
                .expect(RequestMatch::tool_output("call_imp_blocked"))
                .after(&imp_try_blocked)
                .check(|request| {
                    let text = request
                        .tool_output_text("call_imp_blocked")
                        .context("missing call_imp_blocked output")?;
                    let envelope: Value = serde_json::from_str(&text)?;
                    ensure!(
                        envelope["phase"] != "succeeded",
                        "claiming blocked task t2 should have failed: {envelope}"
                    );
                    Ok(())
                })
                .reply(Reply::function_call(
                    "call_imp_forbidden",
                    "tools_call",
                    json!({
                        "tool": "team.shutdown",
                        "input": {"disband": true}
                    }),
                ));

            let imp_nudge_researcher = model
                .expect(RequestMatch::tool_output("call_imp_forbidden"))
                .after(&imp_try_lead_only)
                .check(|request| {
                    let text = request
                        .tool_output_text("call_imp_forbidden")
                        .context("missing call_imp_forbidden output")?;
                    let envelope: Value = serde_json::from_str(&text)?;
                    ensure!(
                        envelope["phase"] != "succeeded",
                        "subagent call to lead-only team.shutdown must fail: {envelope}"
                    );
                    Ok(())
                })
                .reply(Reply::tool_call(
                    "call_imp_nudge_res",
                    "team.message",
                    json!({
                        "to": "researcher",
                        "message": "ready-for-t1-findings"
                    }),
                ));

            let imp_wait = model
                .expect(RequestMatch::tool_output("call_imp_nudge_res"))
                .after(&imp_nudge_researcher)
                .check(|request| model_tool_succeeded(request, "call_imp_nudge_res"))
                .reply(Reply::tool_call(
                    "call_imp_wait",
                    "team.wait",
                    json!({"timeout_ms": 30000}),
                ));

            let imp_claim_next = model
                .expect(RequestMatch::tool_output("call_imp_wait"))
                .after(&imp_wait)
                .check(|request| {
                    model_tool_succeeded(request, "call_imp_wait")?;
                    ensure!(
                        request.body.to_string().contains("t1-findings-ready"),
                        "implementer did not receive peer message from researcher"
                    );
                    Ok(())
                })
                .reply(Reply::tool_call(
                    "call_imp_claim_next",
                    "team.task_claim",
                    json!({}),
                ));

            let imp_complete_t2 = model
                .expect(RequestMatch::tool_output("call_imp_claim_next"))
                .after(&imp_claim_next)
                .check(|request| model_tool_succeeded(request, "call_imp_claim_next"))
                .reply(Reply::tool_call(
                    "call_imp_complete_t2",
                    "team.task_update",
                    json!({
                        "task_id": "t2",
                        "status": "completed",
                        "result_summary": "Patched cleanly"
                    }),
                ));

            let imp_broadcast = model
                .expect(RequestMatch::tool_output("call_imp_complete_t2"))
                .after(&imp_complete_t2)
                .check(|request| model_tool_succeeded(request, "call_imp_complete_t2"))
                .reply(Reply::tool_call(
                    "call_imp_broadcast",
                    "team.broadcast",
                    json!({"message": "team-all-tasks-done"}),
                ));

            model
                .expect(RequestMatch::tool_output("call_imp_broadcast"))
                .after(&imp_broadcast)
                .check(|request| model_tool_succeeded(request, "call_imp_broadcast"))
                .reply(Reply::text("implementer-finished"));

            let lead_mid_status = model
                .expect(RequestMatch::tool_output("call_team_spawn_implementer"))
                .after(&lead_spawn_implementer)
                .check(|request| model_tool_succeeded(request, "call_team_spawn_implementer"))
                .reply(Reply::tool_call("call_lead_mid_status", "team.status", json!({})));

            // `team.status` contract is now in context, so `.held()` holds this round directly.
            let lead_status = model
                .expect(RequestMatch::tool_output("call_lead_mid_status"))
                .after(&lead_mid_status)
                .check(|request| model_tool_succeeded(request, "call_lead_mid_status"))
                .reply(Reply::tool_call("call_lead_status", "team.status", json!({})).held());

            model
                .expect(RequestMatch::tool_output("call_lead_status"))
                .after(&lead_status)
                .check(|request| model_tool_succeeded(request, "call_lead_status"))
                .reply(Reply::text("runtime-team-lead-complete"));

            let run = user.send("runtime-team-lead-start").await?;
            lead_status.observed().await?;

            // Live REST snapshot should list lead + both spawned teammates.
            let mid_team = user
                .client()
                .session_team(user.id())
                .await?
                .team
                .context("active team snapshot during run")?;
            ensure!(mid_team.name == "release-squad");
            ensure!(mid_team.active);
            let researcher_id = mid_team
                .members
                .iter()
                .find(|m| m.name == "researcher")
                .map(|m| m.agent_id)
                .context("researcher member in team snapshot")?;
            let implementer_id = mid_team
                .members
                .iter()
                .find(|m| m.name == "implementer")
                .map(|m| m.agent_id)
                .context("implementer member in team snapshot")?;
            let researcher = case.user().attach_session(researcher_id).await?;
            let implementer = case.user().attach_session(implementer_id).await?;

            researcher
                .wait_state("researcher settles completed", |state| {
                    state.session.agent_status == Some(AgentStatus::Completed)
                })
                .await?;
            implementer
                .wait_state("implementer settles completed", |state| {
                    state.session.agent_status == Some(AgentStatus::Completed)
                })
                .await?;

            // Release lead final status check and let lead finish.
            lead_status.release();
            let result = run.wait_settled().await?;
            result.assert_succeeded()?;
            result.assert_assistant_text("runtime-team-lead-complete")?;

            // Verify structured tool payloads across lead and teammates.
            let res_update = raw_tool_payload(&researcher, "team.task_update").await?;
            ensure!(res_update["unblocked_task_ids"] == json!(["t2"]));
            let imp_claim = raw_tool_payload(&implementer, "team.task_claim").await?;
            ensure!(imp_claim["claimed"] == true && imp_claim["task"]["id"] == "t2");
            let imp_broadcast = raw_tool_payload(&implementer, "team.broadcast").await?;
            ensure!(imp_broadcast["delivered_count"] == 2);
            let final_status = raw_tool_payload(&user, "team.status").await?;
            ensure!(final_status["active"] == true);
            ensure!(final_status["team"]["task_counts"]["completed"] == 2);

            // Both lead and teammate session IDs resolve the same REST team snapshot.
            let lead_rest = user
                .client()
                .session_team(user.id())
                .await?
                .team
                .context("lead REST team snapshot")?;
            let member_rest = user
                .client()
                .session_team(researcher_id)
                .await?
                .team
                .context("teammate REST team snapshot")?;
            ensure!(lead_rest.name == "release-squad" && member_rest.name == "release-squad");
            ensure!(lead_rest.members.len() == 3);
            ensure!(lead_rest.task_counts.completed == 2);
            ensure!(lead_rest.tasks.len() == 2);

            // Restart the server and verify durable SQLite persistence of team & task board.
            case.restart().await?;
            let reloaded = case.user().attach_session(user.id()).await?;
            let after_restart = reloaded
                .client()
                .session_team(user.id())
                .await?
                .team
                .context("team snapshot must persist across server restart")?;
            ensure!(after_restart.name == "release-squad" && after_restart.active);
            ensure!(after_restart.task_counts.completed == 2);
            ensure!(
                after_restart
                    .tasks
                    .iter()
                    .find(|t| t.task.id == "t1")
                    .and_then(|t| t.task.result_summary.as_deref())
                    == Some("API audit clean")
            );
            ensure!(
                after_restart
                    .tasks
                    .iter()
                    .find(|t| t.task.id == "t2")
                    .and_then(|t| t.task.result_summary.as_deref())
                    == Some("Patched cleanly")
            );

            // Disband via REST API and verify persisted inactive state + final summary.
            let disbanded = reloaded
                .client()
                .shutdown_session_team(
                    user.id(),
                    agena_domain::agent_teams::AgentTeamShutdownHttpRequest {
                        target: None,
                        disband: true,
                        summary: Some("All deliverables verified".into()),
                    },
                )
                .await?
                .team
                .context("disbanded team snapshot")?;
            ensure!(!disbanded.active);
            ensure!(
                disbanded
                    .goal
                    .as_deref()
                    .is_some_and(|goal| goal.contains("All deliverables verified"))
            );

            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn team_worktree_isolation_and_subagent_budget_guardrails() -> TestResult {
    super::fixture_without_memory()
        .env("AGENA_SANDBOX", "disabled")
        .expect_plugin("agena.team")
        .workspace_config(json!({
            "session": {
                "subagent_budget": {
                    "max_active_subagents": 1,
                    "max_tree_tokens": 2000,
                    "on_exceed": "throttle_subagents",
                    "throttled_concurrency_cap": 1
                }
            }
        }))
        .run(|case| async move {
            let git = |args: &[&str]| -> Result<()> {
                let output = std::process::Command::new("git")
                    .args(args)
                    .current_dir(case.workspace())
                    .output()?;
                ensure!(
                    output.status.success(),
                    "git {args:?}: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                Ok(())
            };
            git(&["init", "-q"])?;
            tokio::fs::write(case.workspace().join("tracked.txt"), "base-checkout\n").await?;
            git(&["add", "tracked.txt"])?;
            git(&[
                "-c",
                "user.name=Team Worktree Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "initial",
            ])?;

            let user = case.user().new_session().await?;
            allow_permissions(&user).await?;
            let model = case.model();

            let lead_create = model
                .expect(RequestMatch::user_text("worktree-budget-start"))
                .reply(Reply::tool_call(
                    "call_wt_team_create",
                    "team.create",
                    json!({
                        "name": "isolated-squad",
                        "goal": "Edit safely in isolated worktrees"
                    }),
                ));

            let lead_spawn_a = model
                .expect(RequestMatch::tool_output("call_wt_team_create"))
                .after(&lead_create)
                .check(|request| model_tool_succeeded(request, "call_wt_team_create"))
                .reply(Reply::tool_call(
                    "call_wt_spawn_a",
                    "team.spawn",
                    json!({
                        "name": "editor_a",
                        "profile": "worker",
                        "specialty": "isolated-edits",
                        "isolation": "worktree",
                        "prompt": "editor-a-worktree-start",
                        "timeout_ms": 60000
                    }),
                ));

            let editor_a_wait = model
                .expect(RequestMatch::user_text("editor-a-worktree-start"))
                .reply(Reply::tool_call(
                    "call_editor_a_wait",
                    "team.wait",
                    json!({"timeout_ms": 30000}),
                ));

            let editor_a_write = model
                .expect(RequestMatch::tool_output("call_editor_a_wait"))
                .after(&editor_a_wait)
                .check(|request| {
                    model_tool_succeeded(request, "call_editor_a_wait")?;
                    ensure!(request.body.to_string().contains("proceed-worktree-write"));
                    Ok(())
                })
                .reply(Reply::tool_call(
                    "call_editor_a_write",
                    "fs.write",
                    json!({
                        "path": "isolated.txt",
                        "content": "written-only-in-worktree\n"
                    }),
                ));

            model
                .expect(RequestMatch::tool_output("call_editor_a_write"))
                .after(&editor_a_write)
                .check(|request| model_tool_succeeded(request, "call_editor_a_write"))
                .reply(
                    Reply::text("editor-a-worktree-done")
                        .usage(agena_testkit::Usage::tokens(1500, 1000)),
                );

            let lead_spawn_b_capped = model
                .expect(RequestMatch::tool_output("call_wt_spawn_a"))
                .after(&lead_spawn_a)
                .check(|request| model_tool_succeeded(request, "call_wt_spawn_a"))
                .reply(Reply::tool_call(
                    "call_wt_spawn_b_capped",
                    "team.spawn",
                    json!({
                        "name": "editor_b",
                        "profile": "worker",
                        "isolation": "worktree",
                        "prompt": "editor-b-must-be-capped",
                        "timeout_ms": 60000
                    }),
                ));

            let lead_wake_a = model
                .expect(RequestMatch::tool_output("call_wt_spawn_b_capped"))
                .after(&lead_spawn_b_capped)
                .check(|request| {
                    let text = request
                        .tool_output_text("call_wt_spawn_b_capped")
                        .context("missing call_wt_spawn_b_capped output")?;
                    let envelope: Value = serde_json::from_str(&text)?;
                    ensure!(
                        envelope["phase"] != "succeeded",
                        "second concurrent teammate must be capped by max_active_subagents: {envelope}"
                    );
                    ensure!(
                        text.contains("max_active_subagents"),
                        "expected max_active_subagents error detail, got: {text}"
                    );
                    Ok(())
                })
                .reply(Reply::tool_call(
                    "call_wt_wake_a",
                    "team.message",
                    json!({
                        "to": "editor_a",
                        "message": "proceed-worktree-write"
                    }),
                ));

            model
                .expect(RequestMatch::tool_output("call_wt_wake_a"))
                .after(&lead_wake_a)
                .check(|request| model_tool_succeeded(request, "call_wt_wake_a"))
                .reply(Reply::text("lead-worktree-turn-complete"));

            let run = user.send("worktree-budget-start").await?;
            let result = run.wait_settled().await?;
            result.assert_succeeded()?;
            result.assert_assistant_text("lead-worktree-turn-complete")?;

            let mid_team = user
                .client()
                .session_team(user.id())
                .await?
                .team
                .context("team snapshot after turn 1")?;
            let editor_a_id = mid_team
                .members
                .iter()
                .find(|m| m.name == "editor_a")
                .map(|m| m.agent_id)
                .context("editor_a member in snapshot")?;
            let editor_a = case.user().attach_session(editor_a_id).await?;
            editor_a
                .wait_state("editor_a settles completed", |state| {
                    state.session.agent_status == Some(AgentStatus::Completed)
                })
                .await?;

            let team = user
                .client()
                .session_team(user.id())
                .await?
                .team
                .context("final team snapshot")?;
            let editor_member = team
                .members
                .iter()
                .find(|m| m.name == "editor_a")
                .context("editor_a in final snapshot")?;
            let wt_path = editor_member
                .worktree_path
                .as_deref()
                .context("modified teammate worktree must be retained and reported")?;
            ensure!(
                std::path::Path::new(wt_path) != case.workspace(),
                "worktree path must be isolated from main workspace"
            );
            ensure!(
                std::path::Path::new(wt_path).join("isolated.txt").exists(),
                "teammate write must exist inside its isolated worktree: {wt_path}"
            );
            ensure!(
                !case.workspace().join("isolated.txt").exists(),
                "teammate worktree write must not pollute the parent workspace"
            );

            let budget = team
                .budget
                .as_ref()
                .context("session.subagent_budget snapshot must be reported")?;
            ensure!(budget.active_subagents == 0);
            ensure!(budget.max_active_subagents == Some(1));
            ensure!(
                budget.used_tokens >= 2500,
                "expected >= 2500 tree tokens, got {}",
                budget.used_tokens
            );
            ensure!(budget.max_tree_tokens == Some(2000));
            ensure!(budget.exceeded);

            // Switch native subagent_budget on_exceed to `block` and verify the next turn is blocked.
            case.settings()
                .set(
                    agena_testkit::SettingsLayer::Workspace,
                    "session.subagent_budget",
                    json!({
                        "max_active_subagents": 1,
                        "max_tree_tokens": 2000,
                        "on_exceed": "block"
                    }),
                    agena_testkit::EditOptions::default(),
                )
                .await?
                .require_success()?;
            case.settings().reload_and_wait().await?;
            case.settings()
                .with_timeout(Duration::from_secs(20))
                .wait_loaded("/config/session/subagent_budget/on_exceed", json!("block"))
                .await?;
            let blocked = user
                .send("blocked-by-native-subagent-budget")
                .await?
                .wait_settled()
                .await?;
            blocked.assert_failed()?;

            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn team_worktree_review_integrate_and_discard_end_to_end() -> TestResult {
    super::fixture_without_memory()
        .env("AGENA_SANDBOX", "disabled")
        .expect_plugin("agena.team")
        .run(|case| async move {
            let git = |args: &[&str]| -> Result<()> {
                let output = std::process::Command::new("git")
                    .args(args)
                    .current_dir(case.workspace())
                    .output()?;
                ensure!(
                    output.status.success(),
                    "git {args:?}: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                Ok(())
            };
            git(&["init", "-q"])?;
            tokio::fs::write(case.workspace().join("tracked.txt"), "line1\n").await?;
            git(&["add", "tracked.txt"])?;
            git(&[
                "-c",
                "user.name=Worktree Review Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "initial",
            ])?;

            let user = case.user().new_session().await?;
            allow_permissions(&user).await?;
            let model = case.model();

            let lead_create = model
                .expect(RequestMatch::user_text("review-loop-turn-1"))
                .reply(Reply::tool_call(
                    "call_rev_create",
                    "team.create",
                    json!({
                        "name": "review-squad",
                        "goal": "Review and safely integrate teammate worktree edits"
                    }),
                ));

            let lead_spawn_a = model
                .expect(RequestMatch::tool_output("call_rev_create"))
                .after(&lead_create)
                .check(|request| model_tool_succeeded(request, "call_rev_create"))
                .reply(Reply::tool_call(
                    "call_rev_spawn_a",
                    "team.spawn",
                    json!({
                        "name": "editor_a",
                        "profile": "worker",
                        "isolation": "worktree",
                        "prompt": "editor-a-modify-files",
                        "timeout_ms": 60000
                    }),
                ));

            model
                .expect(RequestMatch::tool_output("call_rev_spawn_a"))
                .after(&lead_spawn_a)
                .check(|request| model_tool_succeeded(request, "call_rev_spawn_a"))
                .reply(Reply::text("spawned-editor-a"));

            let editor_a_edit_tracked = model
                .expect(RequestMatch::user_text("editor-a-modify-files"))
                .reply(Reply::tool_call(
                    "call_editor_a_tracked",
                    "fs.write",
                    json!({
                        "path": "tracked.txt",
                        "content": "line1\nline2-from-worktree\n",
                        "expected_sha256": "cd205f1f8b8ab1bf7da554fd3460b5d377c587eb7fa4f394c3f403af3a787a1b"
                    }),
                ));

            let editor_a_add_file = model
                .expect(RequestMatch::tool_output("call_editor_a_tracked"))
                .after(&editor_a_edit_tracked)
                .check(|request| model_tool_succeeded(request, "call_editor_a_tracked"))
                .reply(Reply::tool_call(
                    "call_editor_a_added",
                    "fs.write",
                    json!({
                        "path": "added.txt",
                        "content": "new-file-from-worktree\n"
                    }),
                ));

            model
                .expect(RequestMatch::tool_output("call_editor_a_added"))
                .after(&editor_a_add_file)
                .check(|request| model_tool_succeeded(request, "call_editor_a_added"))
                .reply(Reply::text("editor-a-edits-complete"));

            // Turn 1: create team and spawn editor_a.
            user.send("review-loop-turn-1")
                .await?
                .wait_settled()
                .await?
                .assert_succeeded()?;

            let snap1 = user
                .client()
                .session_team(user.id())
                .await?
                .team
                .context("team snapshot after spawning editor_a")?;
            let editor_a_id = snap1
                .members
                .iter()
                .find(|m| m.name == "editor_a")
                .map(|m| m.agent_id)
                .context("editor_a member")?;
            let editor_a = case.user().attach_session(editor_a_id).await?;
            editor_a
                .wait_state("editor_a settles completed", |state| {
                    state.session.agent_status == Some(AgentStatus::Completed)
                })
                .await?;

            // Before integration, parent workspace must remain untouched.
            ensure!(
                tokio::fs::read_to_string(case.workspace().join("tracked.txt")).await? == "line1\n"
            );
            ensure!(!case.workspace().join("added.txt").exists());

            // Turn 2: lead calls worktree_diff -> check_only integrate -> real integrate + cleanup -> spawns editor_b.
            let lead_diff = model
                .expect(RequestMatch::user_text("review-loop-turn-2"))
                .reply(Reply::tool_call(
                    "call_wt_diff",
                    "team.worktree_diff",
                    json!({ "target": "editor_a" }),
                ));

            let lead_check = model
                .expect(RequestMatch::tool_output("call_wt_diff"))
                .after(&lead_diff)
                .check(|request| model_tool_succeeded(request, "call_wt_diff"))
                .reply(Reply::tool_call(
                    "call_wt_check",
                    "team.worktree_integrate",
                    json!({
                        "target": "editor_a",
                        "check_only": true
                    }),
                ));

            let lead_apply = model
                .expect(RequestMatch::tool_output("call_wt_check"))
                .after(&lead_check)
                .check(|request| model_tool_succeeded(request, "call_wt_check"))
                .reply(Reply::tool_call(
                    "call_wt_apply",
                    "team.worktree_integrate",
                    json!({
                        "target": "editor_a",
                        "cleanup_after": true
                    }),
                ));

            let lead_spawn_b = model
                .expect(RequestMatch::tool_output("call_wt_apply"))
                .after(&lead_apply)
                .check(|request| model_tool_succeeded(request, "call_wt_apply"))
                .reply(Reply::tool_call(
                    "call_rev_spawn_b",
                    "team.spawn",
                    json!({
                        "name": "editor_b",
                        "profile": "worker",
                        "isolation": "worktree",
                        "prompt": "editor-b-throwaway",
                        "timeout_ms": 60000
                    }),
                ));

            model
                .expect(RequestMatch::tool_output("call_rev_spawn_b"))
                .after(&lead_spawn_b)
                .check(|request| model_tool_succeeded(request, "call_rev_spawn_b"))
                .reply(Reply::text("review-loop-turn-2-complete"));

            let editor_b_write = model
                .expect(RequestMatch::user_text("editor-b-throwaway"))
                .reply(Reply::tool_call(
                    "call_editor_b_write",
                    "fs.write",
                    json!({
                        "path": "throwaway.txt",
                        "content": "discard-me\n"
                    }),
                ));

            model
                .expect(RequestMatch::tool_output("call_editor_b_write"))
                .after(&editor_b_write)
                .check(|request| model_tool_succeeded(request, "call_editor_b_write"))
                .reply(Reply::text("editor-b-done"));

            let turn2 = user.send("review-loop-turn-2").await?.wait_settled().await?;
            turn2.assert_succeeded()?;
            turn2.assert_assistant_text("review-loop-turn-2-complete")?;

            let diff_payload = raw_tool_payload(&user, "team.worktree_diff").await?;
            ensure!(diff_payload["files_changed"] == 2);
            ensure!(
                diff_payload["diff"]
                    .as_str()
                    .is_some_and(|d| d.contains("line2-from-worktree") && d.contains("new-file-from-worktree"))
            );

            // Both tracked modification and untracked new file must now live in the parent workspace.
            ensure!(
                tokio::fs::read_to_string(case.workspace().join("tracked.txt")).await?
                    == "line1\nline2-from-worktree\n"
            );
            ensure!(
                tokio::fs::read_to_string(case.workspace().join("added.txt")).await?
                    == "new-file-from-worktree\n"
            );

            let snap2 = user
                .client()
                .session_team(user.id())
                .await?
                .team
                .context("team snapshot after integrating editor_a")?;
            ensure!(
                snap2
                    .members
                    .iter()
                    .find(|m| m.name == "editor_a")
                    .and_then(|m| m.worktree_path.as_deref())
                    .is_none(),
                "cleaned-up editor_a worktree path should be cleared"
            );

            let editor_b_id = snap2
                .members
                .iter()
                .find(|m| m.name == "editor_b")
                .map(|m| m.agent_id)
                .context("editor_b member")?;
            let editor_b = case.user().attach_session(editor_b_id).await?;
            editor_b
                .wait_state("editor_b settles completed", |state| {
                    state.session.agent_status == Some(AgentStatus::Completed)
                })
                .await?;

            // Inspect editor_b diff via REST, then discard its worktree safely via REST.
            let rest_diff = user
                .client()
                .session_team_worktree_diff(user.id(), "editor_b")
                .await?;
            ensure!(rest_diff.files_changed == 1);
            ensure!(rest_diff.entries.iter().any(|e| e.path == "throwaway.txt"));

            let discard = user
                .client()
                .session_team_worktree_discard(
                    user.id(),
                    "editor_b",
                    agena_domain::agent_teams::AgentTeamWorktreeDiscardHttpRequest { force: true },
                )
                .await?;
            ensure!(discard.removed);
            ensure!(!case.workspace().join("throwaway.txt").exists());
            let snap3 = user
                .client()
                .session_team(user.id())
                .await?
                .team
                .context("team snapshot after discarding editor_b")?;
            ensure!(
                snap3
                    .members
                    .iter()
                    .find(|m| m.name == "editor_b")
                    .and_then(|m| m.worktree_path.as_deref())
                    .is_none(),
                "discarded editor_b worktree path should be cleared"
            );

            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_file_checkpoints_and_synchronized_rewind_restore_workspace() -> TestResult {
    super::fixture_without_memory()
        .env("AGENA_SANDBOX", "disabled")
        .run(|case| async move {
            let git = |args: &[&str]| -> Result<String> {
                let output = std::process::Command::new("git")
                    .args(args)
                    .current_dir(case.workspace())
                    .output()?;
                ensure!(
                    output.status.success(),
                    "git {args:?}: {}",
                    String::from_utf8_lossy(&output.stderr)
                );
                Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
            };
            git(&["init", "-q"])?;
            tokio::fs::write(case.workspace().join("app.txt"), "v1\n").await?;
            git(&["add", "app.txt"])?;
            git(&[
                "-c",
                "user.name=Checkpoint Fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "initial",
            ])?;
            let head_before = git(&["rev-parse", "HEAD"])?;

            let user = case.user().new_session().await?;
            allow_permissions(&user).await?;
            let model = case.model();

            let write_app = model
                .expect(RequestMatch::user_text("checkpoint-turn-1"))
                .reply(Reply::tool_call(
                    "call_cp_edit",
                    "fs.write",
                    json!({
                        "path": "app.txt",
                        "content": "v2-mutated\n",
                        "expected_sha256": "2d27fbdf4e8ca207afbfa388ca9172fbcc6c70e534af2476b3b704f87debadcf"
                    }),
                ));

            let write_extra = model
                .expect(RequestMatch::tool_output("call_cp_edit"))
                .after(&write_app)
                .check(|request| model_tool_succeeded(request, "call_cp_edit"))
                .reply(Reply::tool_call(
                    "call_cp_extra",
                    "fs.write",
                    json!({
                        "path": "extra.txt",
                        "content": "created-in-turn-1\n"
                    }),
                ));

            model
                .expect(RequestMatch::tool_output("call_cp_extra"))
                .after(&write_extra)
                .check(|request| model_tool_succeeded(request, "call_cp_extra"))
                .reply(Reply::text("checkpoint-turn-1-done"));

            let turn1 = user.send("checkpoint-turn-1").await?.wait_settled().await?;
            turn1.assert_succeeded()?;
            turn1.assert_assistant_text("checkpoint-turn-1-done")?;

            ensure!(
                tokio::fs::read_to_string(case.workspace().join("app.txt")).await?
                    == "v2-mutated\n"
            );
            ensure!(case.workspace().join("extra.txt").exists());

            // Automatic checkpoint should exist for Turn 1's user message.
            let checkpoints = user
                .client()
                .list_session_checkpoints(user.id())
                .await?
                .checkpoints;
            ensure!(
                !checkpoints.is_empty(),
                "expected automatic workspace checkpoint before turn 1"
            );
            let entry_id = checkpoints[0].entry_id;

            let diff = user
                .client()
                .session_checkpoint_diff(user.id(), entry_id)
                .await?;
            ensure!(
                diff.files_changed == 2,
                "expected 2 changed files since checkpoint, got {}: {}",
                diff.files_changed,
                diff.diff
            );
            ensure!(diff.diff.contains("v2-mutated") && diff.diff.contains("created-in-turn-1"));

            // Rewind both transcript and workspace files to before Turn 1.
            user.client()
                .rewind_session_with_files(
                    user.id(),
                    entry_id,
                    agena_domain::RewindMode::InPlace,
                    true,
                )
                .await?;

            ensure!(
                tokio::fs::read_to_string(case.workspace().join("app.txt")).await? == "v1\n",
                "app.txt should be restored to v1"
            );
            ensure!(
                !case.workspace().join("extra.txt").exists(),
                "extra.txt created after checkpoint should be removed"
            );
            ensure!(
                git(&["rev-parse", "HEAD"])? == head_before,
                "HEAD must remain untouched by shadow checkpoint restore"
            );
            ensure!(
                git(&["status", "--porcelain"])?.is_empty(),
                "git working tree and index must stay clean after restore"
            );

            let state = user.client().get_session_state(user.id()).await?;
            ensure!(
                !state
                    .parts
                    .iter()
                    .any(|p| p.content.to_string().contains("checkpoint-turn-1-done")),
                "transcript must be rewound in place"
            );

            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn agent_plugins_coexist_with_mixed_quickjs_and_node_runtimes_and_hot_switch() -> TestResult {
    let dir = tempfile::tempdir()?;
    let qjs_root = dir.path().join("qjs-plugin");
    let node_root = dir.path().join("node-plugin");
    std::fs::create_dir_all(qjs_root.join(".claude-plugin"))?;
    std::fs::create_dir_all(qjs_root.join("workflows"))?;
    std::fs::create_dir_all(node_root.join(".claude-plugin"))?;
    std::fs::create_dir_all(node_root.join("workflows"))?;

    std::fs::write(
        qjs_root.join(".claude-plugin/plugin.json"),
        r#"{"name":"qjs-demo"}"#,
    )?;
    std::fs::write(
        qjs_root.join("workflows/detect.js"),
        r#"
export const meta = { name: "detect", description: "Detect active JS runtime" };
const engine = typeof process === "object" && process?.versions?.node ? "node" : "quickjs";
return { plugin: "qjs-demo", engine };
"#,
    )?;

    std::fs::write(
        node_root.join(".claude-plugin/plugin.json"),
        r#"{"name":"node-demo"}"#,
    )?;
    std::fs::write(
        node_root.join("workflows/zip.mjs"),
        r#"
export const meta = { name: "zip", description: "Compress using native node:zlib" };
const zlib = await import("node:zlib");
const gz = zlib.gzipSync(Buffer.from("mixed-engine-ok", "utf8"));
const text = zlib.gunzipSync(gz).toString("utf8");
return { plugin: "node-demo", engine: "node", text, bytes: gz.length };
"#,
    )?;

    let qjs_path = qjs_root.canonicalize()?;
    let node_path = node_root.canonicalize()?;

    fixture()
        .env("AGENA_SANDBOX", "disabled")
        .configure_global(move |config| {
            config["plugins"]["list"]["vendor.qjs"] = json!({
                "package": {
                    "kind": "agent_plugin",
                    "path": qjs_path,
                    "js_runtime": "quickjs"
                }
            });
            config["plugins"]["list"]["vendor.node"] = json!({
                "package": {
                    "kind": "agent_plugin",
                    "path": node_path,
                    "js_runtime": "node"
                }
            });
        })
        .expect_plugin("vendor.qjs")
        .expect_plugin("vendor.node")
        .run(|case| async move {
            let user = case.user().new_session().await?;
            allow_permissions(&user).await?;

            // 1. Inspect both plugins via GET /api/v1/plugins/{id}/js-runtime.
            let qjs_info = user.client().plugin_js_runtime("vendor.qjs").await?;
            ensure!(qjs_info["effective_js_runtime"] == "quickjs", "{qjs_info}");
            ensure!(qjs_info["js_runtime"] == "quickjs", "{qjs_info}");
            ensure!(qjs_info["recommended_js_runtime"].is_null(), "{qjs_info}");
            ensure!(
                qjs_info["node_version"]
                    .as_str()
                    .is_some_and(|v| !v.is_empty()),
                "expected local node_version detection: {qjs_info}"
            );

            let node_info = user.client().plugin_js_runtime("vendor.node").await?;
            ensure!(node_info["effective_js_runtime"] == "node", "{node_info}");
            ensure!(node_info["recommended_js_runtime"] == "node", "{node_info}");
            ensure!(
                node_info["node_runtime_reasons"]
                    .as_array()
                    .is_some_and(|reasons| reasons
                        .iter()
                        .any(|r| r.as_str().is_some_and(|s| s.contains("node:zlib")))),
                "expected node:zlib recommendation reason: {node_info}"
            );

            let parse_workflow_result = |res: &agena_testkit::ToolResult| -> Result<Value> {
                let envelope = res.json()?;
                let inner = envelope["text"]
                    .as_str()
                    .context("missing workflow text payload")?;
                Ok(serde_json::from_str(inner)?)
            };

            // 2. Execute both plugins side-by-side in the same session.
            let qjs_res = user
                .call_tool("vendor.qjs.workflow", json!({"name": "detect"}))
                .await?;
            qjs_res.assert_succeeded()?;
            let qjs_payload = parse_workflow_result(&qjs_res)?;
            ensure!(
                qjs_payload == json!({"plugin": "qjs-demo", "engine": "quickjs"}),
                "expected vendor.qjs on QuickJS: {qjs_payload}"
            );

            let node_res = user
                .call_tool("vendor.node.workflow", json!({"name": "zip"}))
                .await?;
            node_res.assert_succeeded()?;
            let node_payload = parse_workflow_result(&node_res)?;
            ensure!(
                node_payload["plugin"] == "node-demo"
                    && node_payload["engine"] == "node"
                    && node_payload["text"] == "mixed-engine-ok"
                    && node_payload["bytes"].as_u64().unwrap_or(0) > 0,
                "expected vendor.node on local Node.js: {node_payload}"
            );

            // 3. Hot-switch vendor.qjs from quickjs -> node via PUT /api/v1/plugins/{id}/js-runtime.
            let switched = user
                .client()
                .update_plugin_js_runtime("vendor.qjs", Some("node"))
                .await?;
            ensure!(switched["effective_js_runtime"] == "node", "{switched}");
            ensure!(switched["reload_required"] == true, "{switched}");

            let qjs_after_switch = user
                .call_tool("vendor.qjs.workflow", json!({"name": "detect"}))
                .await?;
            qjs_after_switch.assert_succeeded()?;
            let switched_payload = parse_workflow_result(&qjs_after_switch)?;
            ensure!(
                switched_payload == json!({"plugin": "qjs-demo", "engine": "node"}),
                "expected vendor.qjs to run on Node.js after hot-switch: {switched_payload}"
            );

            // 4. Reset vendor.qjs back to host default (null -> quickjs).
            let reset = user
                .client()
                .update_plugin_js_runtime("vendor.qjs", None)
                .await?;
            ensure!(reset["js_runtime"].is_null(), "{reset}");
            ensure!(reset["effective_js_runtime"] == "quickjs", "{reset}");

            Ok(())
        })
        .await
}
