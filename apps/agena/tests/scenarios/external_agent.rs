use std::{collections::BTreeMap, os::unix::fs::PermissionsExt, path::PathBuf, time::Duration};

use agena_api::{
    Scope,
    commands::CreateSessionParams,
    live::ToolDetailSection,
    resource::{
        PermissionMode, PermissionReplyKind, PermissionScope, SessionUsageLimitBasis,
        UserInputReplyKind,
    },
};
use agena_client::SubscriptionEvent;
use agena_domain::{
    ActivityId, ComposerDocument, ExternalAgent, ExternalAgentOptionChange,
    ExternalAgentOptionKind, ExternalAgentSessionAction, ExternalAgentSessionResult,
    ExternalAgentWorkspaceAction, ExternalAgentWorkspaceResult,
};
use agena_testkit::{Reply, RequestMatch, TestAgenaBuilder, TestResult, UserSession};
use anyhow::{Context, Result, ensure};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

use super::fixture;

fn peers() -> Result<(tempfile::TempDir, TestAgenaBuilder)> {
    let bin = tempfile::tempdir()?;
    for executable in ["agy"] {
        let path = bin.path().join(executable);
        std::fs::write(&path, include_str!("plugins/fake_acp.py"))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(
        std::iter::once(bin.path().to_owned()).chain(std::env::split_paths(&path)),
    )?;
    let builder = fixture()
        // Exercise runtime permissions on hosts that cannot start an MXC worker.
        .configure_global(|config| config["sandbox"] = json!(false))
        .env("PATH", path)
        .env(
            "AGENA_TEST_NEVER_FORWARD",
            "test fixture private environment",
        )
        .env("CLAUDE_CODE_EXECUTABLE", "use bundled Claude Code instead")
        .expect_plugin("agena.fs")
        .seed_file(
            "workspace/acp-input.txt",
            b"acp callback content\n".to_vec(),
        )
        .seed_file(
            "workspace/acp-image.png",
            STANDARD.decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAADElEQVR4nGNgYPgPAAEDAQAIicLsAAAAAElFTkSuQmCC")?,
        );
    Ok((bin, builder))
}

fn composer() -> Result<ComposerDocument> {
    Ok(serde_json::from_value(json!([
        {"type": "text", "text": "check composer"},
        {"type": "activity", "activity": {"id": ActivityId::new(), "payload": {
            "activity_type": "resource", "delivery": "model_input", "kind": "image",
            "name": "acp-image.png", "reference": {"reference_type": "workspace_path", "path": "acp-image.png"},
        }}},
        {"type": "activity", "activity": {"id": ActivityId::new(), "payload": {
            "activity_type": "resource", "kind": "file", "name": "acp-input.txt",
            "reference": {"reference_type": "workspace_path", "path": "acp-input.txt"},
        }}},
        {"type": "activity", "activity": {"id": ActivityId::new(), "payload": {
            "activity_type": "command_reference", "name": "inspect", "skill_id": "example@1/inspect",
            "source": "agena.skills", "content_hash": "1234",
        }}},
    ]))?)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_v1_interruption_preserves_the_native_link_without_resubmitting() -> TestResult {
    recover_interrupted_acp_prompt("1", "before-response", "external_agent.prompt_uncertain", 1)
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_v2_retries_an_uninserted_prompt_with_its_original_key() -> TestResult {
    recover_interrupted_acp_prompt("2", "before-insertion", "", 2).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_v2_reconciles_a_lost_acknowledgment_in_native_history() -> TestResult {
    recover_interrupted_acp_prompt("2", "before-response", "external_agent.prompt_accepted", 2)
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_v2_reconciles_a_lost_acknowledgment_after_a_successful_markerless_replay() -> TestResult
{
    recover_interrupted_acp_prompt(
        "2",
        "markerless-replay",
        "external_agent.prompt_accepted",
        2,
    )
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_v2_retains_an_acknowledged_prompt_without_resubmitting() -> TestResult {
    recover_interrupted_acp_prompt("2", "after-response", "external_agent.prompt_accepted", 1).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_v1_retries_after_an_explicit_preflight_rejection() -> TestResult {
    recover_interrupted_acp_prompt("1", "explicit-rejection", "", 2).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_v2_retries_after_an_explicit_preflight_rejection_without_replay() -> TestResult {
    recover_interrupted_acp_prompt("2", "explicit-rejection", "", 2).await
}

async fn recover_interrupted_acp_prompt(
    version: &'static str,
    mode: &'static str,
    retry_error: &'static str,
    submissions: usize,
) -> TestResult {
    let bin = tempfile::tempdir()?;
    let peer = bin.path().join("agy");
    std::fs::write(&peer, include_str!("plugins/fake_acp_recovery.py"))?;
    std::fs::set_permissions(&peer, std::fs::Permissions::from_mode(0o755))?;
    let path = std::env::join_paths(std::iter::once(bin.path().to_path_buf()).chain(
        std::env::split_paths(&std::env::var_os("PATH").unwrap_or_default()),
    ))?;
    fixture()
        .env("PATH", path)
        .seed_file("workspace/.recovery-version", version.as_bytes().to_vec())
        .seed_file("workspace/.recovery-mode", mode.as_bytes().to_vec())
        .run(|case| async move {
            let ordinary = case.user().new_session().await?;
            let workspace_id = ordinary
                .snapshot()
                .await?
                .session
                .workspace_id
                .context("workspace ID")?;
            let created = ordinary
                .client()
                .create_session_configured(CreateSessionParams {
                    external_agent: Some(ExternalAgent::Antigravity),
                    workspace_id,
                    title: "Recover native submission".into(),
                    parent_id: None,
                    auto_title: false,
                    profile: None,
                    prompts: None,
                })
                .await?;
            let user = case.user().attach_session(created.id).await?;
            user.send("warm up")
                .await?
                .wait_settled()
                .await?
                .assert_succeeded()?;
            let failed = user
                .send("interrupted prompt")
                .await?
                .wait_settled()
                .await?;
            failed.assert_failed()?;
            let retry = user
                .continue_run(Default::default())
                .await?
                .wait_settled()
                .await?;
            if retry_error.is_empty() {
                retry.assert_succeeded()?;
            } else {
                retry.assert_failed()?;
                let parts = user.parts().await?;
                ensure!(
                    parts.iter().any(|part| part.kind == "error"
                        && part.message_id == Some(retry.status.message_id)
                        && part.content["problem"]["code"] == retry_error),
                    "{parts:?}"
                );
            }
            ensure!(retry.status.message_id == failed.status.message_id);
            let followup = user.send("follow up").await?.wait_settled().await?;
            followup.assert_succeeded()?;
            followup.assert_assistant_text("Continued on the original conversation")?;
            let wire =
                tokio::fs::read_to_string(case.workspace().join(".recovery-wire.jsonl")).await?;
            let requests = wire
                .lines()
                .map(serde_json::from_str::<Value>)
                .collect::<Result<Vec<_>, _>>()?;
            ensure!(
                requests
                    .iter()
                    .all(|request| request["id"] == "recovery-native")
            );
            let retries = requests
                .iter()
                .filter(|request| request["input"] == "interrupted prompt")
                .collect::<Vec<_>>();
            ensure!(retries.len() == submissions, "{wire}");
            ensure!(
                retries
                    .iter()
                    .all(|request| request["key"] == retries[0]["key"])
            );
            ensure!(retries[0]["key"].is_string() == (version == "2"));
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn turn_request_limit_preserves_native_continuation() -> TestResult {
    let (_bin, builder) = peers()?;
    builder
        .run(|case| async move {
            let ordinary = case.user().new_session().await?;
            let workspace_id = ordinary
                .snapshot()
                .await?
                .session
                .workspace_id
                .context("workspace ID")?;
            let created = ordinary
                .client()
                .create_session_configured(CreateSessionParams {
                    external_agent: Some(ExternalAgent::Antigravity),
                    workspace_id,
                    title: "ACP request limit".into(),
                    parent_id: None,
                    auto_title: false,
                    profile: None,
                    prompts: None,
                })
                .await?;
            let user = case.user().attach_session(created.id).await?;
            let limited = user
                .send("reach native request limit")
                .await?
                .wait_settled()
                .await?;
            limited.assert_succeeded()?;
            limited.assert_text_contains("Partial native answer")?;
            ensure!(limited.parts.iter().any(|part| {
                part.kind == "notice" && part.content["kind"] == "external_agent_turn_limit"
            }));
            let continued = user
                .send("continue after native request limit")
                .await?
                .wait_settled()
                .await?;
            continued.assert_succeeded()?;
            continued.assert_text_contains("Continued native answer")?;
            Ok(())
        })
        .await
}

async fn read_policy(user: &UserSession, path: PathBuf, mode: &str) -> Result<()> {
    user.client()
        .set_session_permission(
            user.id(),
            serde_json::from_value(json!({
                "tools": {"default": "allow"},
                "path": {"rules": { (path.to_string_lossy()): mode }}
            }))?,
        )
        .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_subagent_tool_calls_isolate_into_mirrored_child_session() -> TestResult {
    let (_bin, builder) = peers()?;
    builder.run(|case| async move {
        let ordinary = case.user().new_session().await?;
        let parent_id = ordinary
            .client()
            .create_session_configured(CreateSessionParams {
                external_agent: Some(ExternalAgent::Antigravity),
                workspace_id: ordinary
                    .snapshot()
                    .await?
                    .session
                    .workspace_id
                    .context("workspace")?,
                title: "ACP subagent isolation".into(),
                parent_id: None,
                auto_title: false,
                profile: None,
                prompts: None,
            })
            .await?
            .id;
        let user = case.user().attach_session(parent_id).await?;
        let run = user
            .send("check subagent isolation")
            .await?
            .wait_settled()
            .await?;
        run.assert_succeeded()?;
        run.assert_assistant_text("Delegation complete.")?;

        // Parent transcript must ONLY show the parent delegation tool, never child tools or notices.
        let parent_tool_names: Vec<String> = run
            .parts
            .iter()
            .filter(|part| part.kind == "tool_call")
            .filter_map(|part| part.content["name"].as_str().map(str::to_owned))
            .collect();
        ensure!(
            parent_tool_names == vec!["Claude Code · Delegate to Research".to_owned()],
            "parent transcript polluted with child tools: {parent_tool_names:?}"
        );
        ensure!(
            !run.parts
                .iter()
                .any(|part| part.kind == "notice" && part.content["title"] == "Child warning"),
            "parent transcript polluted with child notice"
        );

        let details = user.snapshot().await?.execution.external_agent_details;
        let child_meta = details
            .subagents
            .get("native-sub-1")
            .context("mirrored subagent entry")?;
        let child_session_id = child_meta
            .agena_session_id
            .context("mirrored agena_session_id")?;
        ensure!(child_session_id != parent_id);

        // Parent delegation tool presentation links directly to the mirrored child session.
        let delegate_part = run
            .parts
            .iter()
            .find(|part| part.kind == "tool_call")
            .context("delegate tool part")?;
        let presentation = user
            .client()
            .session_tool_detail(parent_id, delegate_part.part_id, ToolDetailSection::Presentation)
            .await?;
        let blocks = presentation.value["blocks"]
            .as_array()
            .context("presentation blocks")?;
        ensure!(
            blocks.iter().any(|block| {
                block["type"] == "agent_session"
                    && block["session_id"].as_i64() == Some(child_session_id)
            }),
            "delegate tool missing agent_session link: {blocks:?}"
        );

        // Child session is discoverable under /api/v1/acp/sessions?parent_id=... and hidden from top-level.
        let server = case.http().await;
        let children_resp = server
            .get(&format!(
                "/api/v1/acp/sessions?parent_id={parent_id}&exclude_subagents=false"
            ))
            .await?;
        ensure!(
            children_resp.status.is_success(),
            "children status {}",
            children_resp.status
        );
        let children_res: Value = children_resp.json()?;
        let children = children_res["items"]
            .as_array()
            .context("children sessions")?;
        let child_row = children
            .iter()
            .find(|item| item["id"].as_i64() == Some(child_session_id))
            .context("child session missing from parent listing")?;
        ensure!(child_row["parent_id"].as_i64() == Some(parent_id));
        ensure!(child_row["relation_kind"] == "subagent");
        ensure!(child_row["title"] == "Research Worker");
        ensure!(child_row["agent_status"] == "completed");

        let top_level_resp = server
            .get("/api/v1/acp/sessions?exclude_subagents=true")
            .await?;
        ensure!(
            top_level_resp.status.is_success(),
            "top-level status {}",
            top_level_resp.status
        );
        let top_level_res: Value = top_level_resp.json()?;
        ensure!(
            !top_level_res["items"]
                .as_array()
                .context("top-level sessions")?
                .iter()
                .any(|item| item["id"].as_i64() == Some(child_session_id)),
            "ACP subagent leaked into top-level ACP session list"
        );

        // Child session has its own isolated transcript with prompt, tool call, notice, and reply.
        let child_user = case.user().attach_session(child_session_id).await?;
        let child_parts = child_user.parts().await?;
        ensure!(
            child_parts.iter().any(|part| {
                part.kind == "tool_call" && part.content["name"] == "Claude Code · Grep codebase"
            }),
            "child session missing its isolated tool call: {child_parts:?}"
        );
        ensure!(
            child_parts
                .iter()
                .any(|part| part.kind == "notice" && part.content["title"] == "Child warning"),
            "child session missing its isolated notice"
        );
        let mut child_user_text = Vec::new();
        let mut child_assistant_text = Vec::new();
        for part in &child_parts {
            if part.role == "user" && part.kind == "text" {
                child_user
                    .client()
                    .write_part_text(child_session_id, part, &mut child_user_text)
                    .await?;
            } else if part.role == "assistant" && part.kind == "text" {
                child_user
                    .client()
                    .write_part_text(child_session_id, part, &mut child_assistant_text)
                    .await?;
            }
        }
        let child_user_text = String::from_utf8(child_user_text)?;
        let child_assistant_text = String::from_utf8(child_assistant_text)?;
        ensure!(
            child_user_text.contains("Audit the module"),
            "child session missing its user prompt: {child_user_text:?}"
        );
        ensure!(
            child_assistant_text.contains("Found 3 matches in module."),
            "child session missing its assistant reply: {child_assistant_text:?}"
        );

        // Mirrored ACP subagent sessions are read-only for direct user prompts.
        let send_err = child_user.send("direct prompt").await;
        ensure!(
            send_err.is_err(),
            "expected direct prompt to read-only ACP subagent session to fail"
        );
        Ok(())
    })
    .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn projects_acp_rich_content_and_session_activity() -> TestResult {
    let (_bin, builder) = peers()?;
    let wav = b"RIFF\x26\x00\x00\x00WAVEfmt \x10\x00\x00\x00\x01\x00\x01\x00\x40\x1f\x00\x00\x80\x3e\x00\x00\x02\x00\x10\x00data\x02\x00\x00\x00\x00\x00";
    builder
        .seed_file("workspace/acp-audio.wav", wav.to_vec())
        .run(|case| async move {
            let ordinary = case.user().new_session().await?;
            let id = ordinary
                .client()
                .create_session_configured(CreateSessionParams {
                    external_agent: Some(ExternalAgent::Antigravity),
                    workspace_id: ordinary
                        .snapshot()
                        .await?
                        .session
                        .workspace_id
                        .context("workspace")?,
                    title: "ACP activity".into(),
                    parent_id: None,
                    auto_title: false,
                    profile: None,
                    prompts: None,
                })
                .await?
                .id;
            let user = case.user().attach_session(id).await?;
            user.client()
                .set_session_permission(
                    id,
                    serde_json::from_value(json!({"tools":{"default":"allow"},"path":{"rules":{
                        (case.workspace().join("acp-input.txt").to_string_lossy()):"readonly",
                        (case.workspace().join("acp-audio.wav").to_string_lossy()):"readonly"
                    }}}))?,
                )
                .await?;
            let activity = |kind, path| {
                json!({"type":"activity","activity":{"id":ActivityId::new(),"payload":{
                    "activity_type":"resource","delivery":"model_input","kind":kind,"name":path,
                    "reference":{"reference_type":"workspace_path","path":path},
                }}})
            };
            let document = serde_json::from_value(json!([
                {"type":"text","text":"check rich projection"},
                activity("file","acp-input.txt"),activity("audio","acp-audio.wav"),
            ]))?;
            let run = user
                .send_document(document, Default::default())
                .await?
                .wait_settled()
                .await?;
            run.assert_succeeded()?;
            run.assert_assistant_text("rich projection accepted")?;
            let details = user.snapshot().await?.execution.external_agent_details;
            let cost = details.cost.context("native cost")?;
            ensure!(cost.amount.as_f64() == Some(1.25) && cost.currency == "credits");
            let billed = user.client().session_cost_summary(id).await?;
            ensure!(billed.external_agent_cost == Some(cost) && billed.recorded_cost_usd == 0.0);
            ensure!(
                details
                    .notices
                    .iter()
                    .any(|notice| notice.title == "Native notice")
            );
            let compact = details
                .compactions
                .iter()
                .find(|item| item.id == "compact")
                .context("compaction")?;
            ensure!(compact.status == "completed" && compact.summary == "Captured summary.");
            let child = details
                .subagents
                .get("native-child")
                .context("native subagent")?;
            ensure!(child.state.as_deref() == Some("idle") && child.messages.len() == 2);
            ensure!(
                child.messages[0].text == "Inspect the fixture"
                    && child.messages[1].text == "Subagent response"
            );

            let part = run
                .parts
                .iter()
                .find(|part| {
                    part.kind == "tool_call" && part.content["name"] == "Claude Code · Native edit"
                })
                .context("native edit")?;
            let input = user
                .client()
                .session_tool_detail(id, part.part_id, ToolDetailSection::Input)
                .await?;
            ensure!(
                input.value["raw_input"]["scope"] == "test",
                "{:?}",
                input.value
            );
            ensure!(input.value["locations"][0]["line"] == 7);
            let output = user
                .client()
                .session_tool_detail(id, part.part_id, ToolDetailSection::Output)
                .await?;
            ensure!(output.value["payload"]["external_agent"]["output"]["modified"] == true);
            ensure!(output.value["attachments"][0]["mime"] == "image/png");
            let human = user
                .client()
                .session_tool_detail(id, part.part_id, ToolDetailSection::Presentation)
                .await?;
            let blocks = human.value["blocks"].as_array().context("tool blocks")?;
            ensure!(blocks.iter().any(|block| {
                block["type"] == "diff"
                    && block["diff"]
                        .as_str()
                        .is_some_and(|diff| diff.contains("-before") && diff.contains("+after"))
            }));
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_agent_forms_stream_and_withdraw_independently_of_the_turn() -> TestResult {
    let (_bin, builder) = peers()?;
    builder
        .run(|case| async move {
            let ordinary = case.user().new_session().await?;
            let created = ordinary
                .client()
                .create_session_configured(CreateSessionParams {
                    external_agent: Some(ExternalAgent::Antigravity),
                    workspace_id: ordinary
                        .snapshot()
                        .await?
                        .session
                        .workspace_id
                        .context("workspace")?,
                    title: "ACP interactions".into(),
                    parent_id: None,
                    auto_title: false,
                    profile: None,
                    prompts: None,
                })
                .await?;
            let user = case.user().attach_session(created.id).await?;

            let pending = user.send("check elicitation").await?;
            let request = pending.wait_user_input().await?;
            let form = request
                .request
                .request
                .as_user_input()
                .context("ACP form")?;
            ensure!(form.body_markdown == "Choose execution settings.");
            ensure!(form.questions.len() == 7 && form.questions[6].optional);
            ensure!(form.questions[1].multiple && !form.questions[1].optional);
            ensure!(form.questions[0].options[0].label == "Europe");
            pending
                .wait_text_contains("streamed while the form was open")
                .await?;
            let mut answers = BTreeMap::from([
                ("0".into(), vec!["Europe".into()]),
                ("1".into(), vec!["Logs".into(), "Statistics".into()]),
                ("2".into(), vec!["9".into()]),
                ("3".into(), vec!["0.25".into()]),
                ("4".into(), vec!["False".into()]),
                ("5".into(), vec!["staging".into()]),
            ]);
            ensure!(
                request.answer(answers.clone()).await.is_err(),
                "accepted an out-of-range integer"
            );
            ensure!(pending.wait_user_input().await?.id() == request.id());
            answers.insert("2".into(), vec!["4".into()]);
            request.answer(answers).await?;
            let run = pending.wait_settled().await?;
            run.assert_succeeded()?;
            run.assert_text_contains("received typed answers")?;

            let pending = user.send("check custom elicitation").await?;
            let request = pending.wait_user_input().await?;
            let form = request
                .request
                .request
                .as_user_input()
                .context("ACP custom form")?;
            ensure!(form.questions.len() == 2);
            ensure!(form.questions[0].options.len() == 3);
            ensure!(form.questions[0].options[2].custom);
            ensure!(form.questions[0].options[2].label == "Other");
            ensure!(form.questions[1].multiple);
            ensure!(form.questions[1].options.len() == 3);
            ensure!(form.questions[1].options[2].custom);
            ensure!(form.questions[1].options[2].label == "Other (free text)");
            request
                .answer(BTreeMap::from([
                    ("0".into(), vec!["Svelte".into()]),
                    ("1".into(), vec!["Auth".into(), "WebSockets".into()]),
                ]))
                .await?;
            let run = pending.wait_settled().await?;
            run.assert_succeeded()?;
            run.assert_text_contains("received folded custom answers")?;

            let pending = user.send("dismiss elicitation").await?;
            pending
                .wait_user_input()
                .await?
                .reply_user_input(UserInputReplyKind::Cancel, BTreeMap::new(), None)
                .await?;
            let run = pending.wait_settled().await?;
            run.assert_succeeded()?;
            run.assert_assistant_text("form declined")?;

            let pending = user.send("withdraw elicitation").await?;
            let withdrawn = pending.wait_user_input().await?;
            tokio::fs::write(case.workspace().join(".acp-withdraw-form"), "").await?;
            pending
                .wait_text_contains("form withdrawn and permission still waiting")
                .await?;
            user.wait_state("only the independent permission stays pending", |state| {
                let requests = state.session.state.pending_interactive_requests();
                requests.len() == 1 && requests[0].request.request_id() != withdrawn.id()
            })
            .await?;
            ensure!(
                withdrawn.answer(BTreeMap::new()).await.is_err(),
                "accepted a reply to a withdrawn request"
            );
            pending
                .wait_user_input()
                .await?
                .answer(BTreeMap::from([("0".into(), vec!["Deny".into()])]))
                .await?;
            let run = pending.wait_settled().await?;
            run.assert_succeeded()?;
            run.assert_text_contains("independent permission resolved")?;

            let pending = user.send("withdraw permission").await?;
            pending.wait_user_input().await?;
            tokio::fs::write(case.workspace().join(".acp-withdraw-permission"), "").await?;
            let run = pending.wait_settled().await?;
            run.assert_succeeded()?;
            run.assert_assistant_text("permission withdrawn")?;

            let pending = user.send("cancel form turn").await?;
            user.wait_state("both interactions are pending", |state| {
                state.session.state.pending_interactive_requests().len() == 2
            })
            .await?;
            pending.cancel().await?;
            pending.wait_settled().await?.assert_cancelled()?;
            ensure!(case.workspace().join(".acp-cancelled-pending").is_file());
            ensure!(
                user.snapshot()
                    .await?
                    .session
                    .state
                    .pending_interactive_requests()
                    .is_empty()
            );
            ensure!(case.model().requests().is_empty());
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_agent_plans_and_context_follow_the_native_conversation() -> TestResult {
    let (_bin, builder) = peers()?;
    builder
        .expect_plugin("agena.plan")
        .run(|case| async move {
            let ordinary = case.user().new_session().await?;
            let id = ordinary
                .client()
                .create_session_configured(CreateSessionParams {
                    external_agent: Some(ExternalAgent::Antigravity),
                    workspace_id: ordinary
                        .snapshot()
                        .await?
                        .session
                        .workspace_id
                        .context("workspace")?,
                    title: "ACP plans and context".into(),
                    parent_id: None,
                    auto_title: false,
                    profile: None,
                    prompts: None,
                })
                .await?
                .id;
            let user = case.user().attach_session(id).await?;
            let initial = user.snapshot().await?.usage;
            ensure!(
                initial.model_context_window_tokens.is_none() && initial.limit_tokens.is_none()
            );
            user.client().session_plan(id, false).await?;

            let pending = user.send("show project plan").await?;
            pending
                .wait_text_contains("plan visible before prompt completion")
                .await?;
            let usage = user.snapshot().await?.usage;
            ensure!(usage.current_tokens == 1200 && usage.limit_tokens == Some(4000));
            ensure!(usage.limit_basis == Some(SessionUsageLimitBasis::ContextWindow));
            ensure!(usage.input_limit_tokens.is_none());
            let plan = user.client().session_plan(id, false).await?;
            ensure!(
                plan.output_text.contains("Legacy step")
                    && plan.output_text.contains("An older approach.")
            );
            ensure!(plan.output_text.contains("- [x] Inspect workspace"));
            ensure!(
                plan.payload.as_ref().context("plan payload")?["current_step"]["title"]
                    == "Refresh notes"
            );

            let mut changes = user
                .client()
                .stream_changes(Scope::Session { session_id: id })
                .await?;
            tokio::fs::write(case.workspace().join(".acp-plan-advance"), "").await?;
            tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    let event = changes.recv().await.context("session changes ended")??;
                    if let SubscriptionEvent::RuntimeSignal(signal) = event
                        && signal.kind == "external_agent_state_changed"
                        && signal.session_id == Some(id)
                    {
                        return Ok::<(), anyhow::Error>(());
                    }
                }
            })
            .await
            .context("live ACP state notification")??;
            drop(changes);
            tokio::fs::write(case.workspace().join(".acp-plan-finish"), "").await?;
            let run = pending.wait_settled().await?;
            run.assert_succeeded()?;
            run.assert_text_contains("project plan revised")?;
            let expected = user.client().session_plan(id, false).await?;
            ensure!(expected.output_text.contains("A revised approach."));
            ensure!(expected.output_text.contains("- [x] Review result"));
            for removed in ["Legacy step", "Refresh notes", "An older approach."] {
                ensure!(!expected.output_text.contains(removed));
            }
            ensure!(
                expected.payload.as_ref().context("plan payload")?["plan"]["phase"] == "completed"
            );
            let usage = user.snapshot().await?.usage;
            ensure!(usage.current_tokens == 400 && usage.model_context_window_tokens == Some(2000));
            let cost = user.client().session_cost_summary(id).await?;
            ensure!(cost.total_tokens == 0 && cost.recorded_cost_usd == 0.0);

            let user = case.user().attach_session(id).await?;
            ensure!(
                user.client().session_plan(id, false).await?.output_text == expected.output_text
            );
            ensure!(user.snapshot().await?.usage.current_tokens == 400);
            let loaded = user.send("check load").await?.wait_settled().await?;
            loaded.assert_succeeded()?;
            loaded.assert_assistant_text("loaded")?;
            let restored = user.client().session_plan(id, false).await?;
            ensure!(
                restored
                    .output_text
                    .contains("The plan restored by Claude.")
            );
            ensure!(restored.output_text.contains("- [x] Review result"));
            let usage = user.snapshot().await?.usage;
            ensure!(usage.current_tokens == 550 && usage.limit_tokens == Some(2400));

            user.client().clear_session(id, true).await?;
            let cleared = user.client().session_plan(id, false).await?;
            ensure!(!cleared.output_text.contains("The plan restored by Claude."));
            ensure!(user.snapshot().await?.usage.limit_tokens.is_none());

            let pending = user.send("cancel plan progress").await?;
            pending
                .wait_text_contains("waiting with a native plan")
                .await?;
            ensure!(
                user.client()
                    .session_plan(id, false)
                    .await?
                    .output_text
                    .contains("Stale if aborted")
            );
            pending.cancel().await?;
            pending.wait_settled().await?.assert_cancelled()?;
            ensure!(
                !user
                    .client()
                    .session_plan(id, false)
                    .await?
                    .output_text
                    .contains("Stale if aborted")
            );
            ensure!(user.snapshot().await?.usage.limit_tokens.is_none());
            ensure!(case.model().requests().is_empty());
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_agent_commands_follow_their_native_conversation() -> TestResult {
    let (_bin, builder) = peers()?;
    builder
        .seed_file("workspace/.acp-catalog", Vec::new())
        .run(|case| async move {
            let ordinary = case.user().new_session().await?;
            let workspace_id = ordinary
                .snapshot()
                .await?
                .session
                .workspace_id
                .context("workspace id")?;
            let create = |agent: ExternalAgent| {
                let title = agent.label().into();
                ordinary
                    .client()
                    .create_session_configured(CreateSessionParams {
                        external_agent: Some(agent),
                        workspace_id,
                        title,
                        parent_id: None,
                        auto_title: false,
                        profile: None,
                        prompts: None,
                    })
            };
            let claude_id = create(ExternalAgent::Antigravity).await?.id;
            let antigravity_id = create(ExternalAgent::Antigravity).await?.id;
            let claude = case.user().attach_session(claude_id).await?;
            let antigravity = case.user().attach_session(antigravity_id).await?;
            let preview = antigravity
                .client()
                .preview_external_agent_options(antigravity_id)
                .await?;
            ensure!(preview.options.is_empty() && preview.preview_commands.is_empty());
            ensure!(!case.workspace().join(".acp-options-opened").exists());
            ensure!(
                claude
                    .snapshot()
                    .await?
                    .execution
                    .external_agent_commands
                    .is_empty()
            );

            let pending = claude.send("/agent:compact").await?;
            pending
                .wait_text_contains("native compact received")
                .await?;
            let commands = claude.snapshot().await?.execution.external_agent_commands;
            ensure!(
                commands
                    .iter()
                    .map(|command| (command.name.as_str(), command.argument_hint.as_deref()))
                    .eq([("compact", None), ("mcp:repo:review", Some("<scope>"))]),
                "unexpected live catalog: {commands:?}"
            );
            ensure!(commands[0].description == "Compact the native context");
            ensure!(
                antigravity
                    .snapshot()
                    .await?
                    .execution
                    .external_agent_commands
                    .is_empty()
            );
            ensure!(
                ordinary
                    .snapshot()
                    .await?
                    .execution
                    .external_agent_commands
                    .is_empty()
            );
            tokio::fs::write(case.workspace().join(".acp-catalog-visible"), "").await?;
            let run = pending.wait_settled().await?;
            run.assert_succeeded()?;
            let parts = claude.parts().await?;
            let input = parts
                .iter()
                .find(|part| part.role == "user" && part.kind == "text")
                .context("saved user input")?;
            let mut text = Vec::new();
            claude
                .client()
                .write_part_text(claude_id, input, &mut text)
                .await?;
            ensure!(text == b"/agent:compact");

            let run = antigravity
                .send("/agent:status")
                .await?
                .wait_settled()
                .await?;
            run.assert_succeeded()?;
            run.assert_assistant_text("native status received")?;
            let other_commands = antigravity
                .snapshot()
                .await?
                .execution
                .external_agent_commands;
            ensure!(
                other_commands
                    .iter()
                    .map(|command| command.name.as_str())
                    .eq(["status", "compact"])
            );
            let run = antigravity
                .send("/agent:compact")
                .await?
                .wait_settled()
                .await?;
            run.assert_succeeded()?;
            run.assert_assistant_text("antigravity native compact received")?;
            ensure!(
                antigravity
                    .snapshot()
                    .await?
                    .execution
                    .external_agent_details
                    .compactions
                    .iter()
                    .any(|item| item.id == "acp-compact-1" && item.status == "completed")
            );
            read_policy(
                &antigravity,
                case.workspace().join("acp-input.txt"),
                "readonly",
            )
            .await?;
            let followup = antigravity
                .send("/agent:compact inspect after compacting")
                .await?
                .wait_settled()
                .await?;
            followup.assert_succeeded()?;
            followup.assert_assistant_text("read through Agena during compact")?;
            ensure!(claude.snapshot().await?.execution.external_agent_commands == commands);

            let claude = case.user().attach_session(claude_id).await?;
            ensure!(claude.snapshot().await?.execution.external_agent_commands == commands);
            let run = claude
                .send(r#"/agent:mcp:repo:review  "scope"  all"#)
                .await?
                .wait_settled()
                .await?;
            run.assert_succeeded()?;
            run.assert_assistant_text("native review received exact arguments")?;
            let replacement = claude.snapshot().await?.execution.external_agent_commands;
            ensure!(replacement.len() == 1 && replacement[0].name == "review");

            let run = claude.send("//agent:compact").await?.wait_settled().await?;
            run.assert_succeeded()?;
            run.assert_assistant_text("escaped command received as text")?;
            ensure!(
                claude
                    .snapshot()
                    .await?
                    .execution
                    .external_agent_commands
                    .is_empty()
            );
            let antigravity = case.user().attach_session(antigravity_id).await?;
            ensure!(
                antigravity
                    .snapshot()
                    .await?
                    .execution
                    .external_agent_commands
                    == other_commands
            );
            antigravity
                .client()
                .clear_session(antigravity_id, true)
                .await?;
            ensure!(
                antigravity
                    .snapshot()
                    .await?
                    .execution
                    .external_agent_commands
                    .is_empty()
            );
            ensure!(case.model().requests().is_empty());
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn external_agent_options_validate_model_and_thinking_before_the_first_prompt() -> TestResult
{
    let (_bin, builder) = peers()?;
    builder
        .run(|case| async move {
            let ordinary = case.user().new_session().await?;
            let workspace_id = ordinary
                .snapshot()
                .await?
                .session
                .workspace_id
                .context("workspace id")?;
            ensure!(
                ordinary
                    .client()
                    .external_agent_options(ordinary.id(), None)
                    .await
                    .is_err()
            );
            let created = ordinary
                .client()
                .create_session_configured(CreateSessionParams {
                    external_agent: Some(ExternalAgent::Antigravity),
                    workspace_id,
                    title: "Agent options".into(),
                    parent_id: None,
                    auto_title: false,
                    profile: None,
                    prompts: None,
                })
                .await?;
            let sid = created.id.to_string();
            let user = case.user().attach_session(created.id).await?;
            let change = |kind, value: &str| {
                Some(ExternalAgentOptionChange {
                    kind,
                    value: Some(value.into()),
                })
            };
            let model = ExternalAgentOptionKind::Model;
            let thought = ExternalAgentOptionKind::ThoughtLevel;

            let options = user
                .client()
                .external_agent_options(created.id, None)
                .await?;
            ensure!(options.selection.is_empty() && options.options.len() == 3);
            ensure!(options.options[0].kind == model && options.options[0].choices.len() == 2);
            ensure!(
                options.options[1]
                    .choices
                    .iter()
                    .all(|choice| choice.value != "high")
            );
            ensure!(
                user.client()
                    .external_agent_options(created.id, change(thought.clone(), "high"))
                    .await
                    .is_err()
            );

            let cli = case
                .run_cli(["sessions", "agent-options", &sid, "--model", "deep"])
                .await?;
            let after: agena_domain::ExternalAgentOptions =
                serde_json::from_str(&cli.require_success()?.stdout)?;
            ensure!(after.selection.get(&model).map(String::as_str) == Some("deep"));
            ensure!(
                after.options[1]
                    .choices
                    .iter()
                    .any(|choice| choice.value == "high")
            );
            let options = user
                .client()
                .external_agent_options(created.id, change(thought.clone(), "high"))
                .await?;
            ensure!(options.selection.get(&thought).map(String::as_str) == Some("high"));
            ensure!(user.parts().await?.is_empty());
            let created_sessions =
                tokio::fs::read_to_string(case.workspace().join(".acp-new-sessions")).await?;
            ensure!(
                created_sessions.lines().count() == 1,
                "expected a single bound native session across option checks: {created_sessions}"
            );

            let user = case.user().attach_session(created.id).await?;
            let run = user.send("check options").await?.wait_settled().await?;
            run.assert_succeeded()?;
            run.assert_assistant_text("model deep, thinking high")?;
            let options = user
                .client()
                .external_agent_options(created.id, change(model.clone(), "fast"))
                .await?;
            ensure!(options.selection.get(&model).map(String::as_str) == Some("fast"));
            ensure!(!options.selection.contains_key(&thought));
            let run = user.send("check options").await?.wait_settled().await?;
            run.assert_succeeded()?;
            run.assert_assistant_text("model fast, thinking low")?;
            let created_sessions =
                tokio::fs::read_to_string(case.workspace().join(".acp-new-sessions")).await?;
            ensure!(
                created_sessions.lines().count() == 1,
                "expected prompts and later option updates to reuse the same native session: {created_sessions}"
            );
            ensure!(case.model().requests().is_empty());
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn antigravity_thought_level_switch_reuses_warm_peer_and_preserves_mcp_permissions()
-> TestResult {
    let (_bin, builder) = peers()?;
    builder
        .seed_file("workspace/.acp-antigravity-catalog", Vec::new())
        .run(|case| async move {
            let ordinary = case.user().new_session().await?;
            let workspace_id = ordinary
                .snapshot()
                .await?
                .session
                .workspace_id
                .context("workspace id")?;
            let created = ordinary
                .client()
                .create_session_configured(CreateSessionParams {
                    external_agent: Some(ExternalAgent::Antigravity),
                    workspace_id,
                    title: "Antigravity warm thought switch".into(),
                    parent_id: None,
                    auto_title: false,
                    profile: None,
                    prompts: None,
                })
                .await?;
            let user = case.user().attach_session(created.id).await?;

            // Turn 1: establishes the warm peer and persistent HTTP MCP bridge,
            // auto-approving Agena MCP permissions without surfacing an input request.
            let turn1 = user
                .send("check warm agena mcp")
                .await?
                .wait_settled()
                .await?;
            turn1.assert_succeeded()?;
            let reply1 = turn1.assistant_text;
            ensure!(
                reply1.contains("thinking=high"),
                "expected initial thought_level=high in turn 1: {reply1}"
            );

            // Switch thought_level on the live warm peer.
            let thought = ExternalAgentOptionKind::ThoughtLevel;
            let updated = user
                .client()
                .external_agent_options(
                    created.id,
                    Some(ExternalAgentOptionChange {
                        kind: thought.clone(),
                        value: Some("low".into()),
                    }),
                )
                .await?;
            ensure!(
                updated.selection.get(&thought).map(String::as_str) == Some("low"),
                "expected thought_level selection to be low: {:?}",
                updated.selection
            );
            ensure!(
                updated
                    .options
                    .iter()
                    .find(|option| option.kind == thought)
                    .map(|option| option.current_value.as_str())
                    == Some("low"),
                "expected advertised thought_level current_value to be low: {:?}",
                updated.options
            );
            // A second consecutive thought_level switch and a session title update
            // must also keep the warm peer and persistent MCP bridge intact.
            let updated_again = user
                .client()
                .external_agent_options(
                    created.id,
                    Some(ExternalAgentOptionChange {
                        kind: thought.clone(),
                        value: Some("xhigh".into()),
                    }),
                )
                .await?;
            ensure!(
                updated_again.selection.get(&thought).map(String::as_str) == Some("xhigh"),
                "expected second thought_level selection to be xhigh: {:?}",
                updated_again.selection
            );
            // Switching model from xhigh to one that does not offer xhigh and back
            // must clear the incompatible override while staying on the same warm peer.
            let model = ExternalAgentOptionKind::Model;
            let switched_model = user
                .client()
                .external_agent_options(
                    created.id,
                    Some(ExternalAgentOptionChange {
                        kind: model.clone(),
                        value: Some("claude-opus-5-5".into()),
                    }),
                )
                .await?;
            ensure!(
                switched_model.selection.get(&model).map(String::as_str)
                    == Some("claude-opus-5-5"),
                "expected model selection to be claude-opus-5-5: {:?}",
                switched_model.selection
            );
            ensure!(
                !switched_model.selection.contains_key(&thought),
                "expected incompatible thought_level override to be cleared on model switch: {:?}",
                switched_model.selection
            );
            let restored_model = user
                .client()
                .external_agent_options(
                    created.id,
                    Some(ExternalAgentOptionChange {
                        kind: model.clone(),
                        value: Some("gemini-4-neon".into()),
                    }),
                )
                .await?;
            ensure!(
                restored_model.selection.get(&model).map(String::as_str)
                    == Some("gemini-4-neon"),
                "expected model selection to be gemini-4-neon: {:?}",
                restored_model.selection
            );
            let restored_thought = user
                .client()
                .external_agent_options(
                    created.id,
                    Some(ExternalAgentOptionChange {
                        kind: thought.clone(),
                        value: Some("low".into()),
                    }),
                )
                .await?;
            ensure!(
                restored_thought.selection.get(&thought).map(String::as_str) == Some("low"),
                "expected restored thought_level selection to be low: {:?}",
                restored_thought.selection
            );
            // Unsupported SetTitle must also leave the warm peer intact.
            ensure!(
                user.client()
                    .external_agent_session(
                        created.id,
                        agena_domain::ExternalAgentSessionAction::SetTitle {
                            title: "Renamed warm Antigravity".into(),
                        },
                    )
                    .await
                    .is_err()
            );
            ensure!(
                !case.workspace().join(".acp-empty-mcp-resumes").exists(),
                "option changes and title updates on warm Antigravity peer must not resume with empty mcpServers on the control plane"
            );

            // Turn 2: must reclaim the exact same warm process and persistent MCP bridge,
            // preserving Agena MCP permission auto-approval under the new thought_level.
            let turn2 = user
                .send("check warm agena mcp")
                .await?
                .wait_settled()
                .await?;
            turn2.assert_succeeded()?;
            let reply2 = turn2.assistant_text;
            let parse_field = |text: &str, key: &str| -> Option<String> {
                text.split_whitespace()
                    .find_map(|token| token.strip_prefix(key).map(str::to_owned))
            };
            ensure!(
                parse_field(&reply1, "pid=") == parse_field(&reply2, "pid="),
                "expected warm Antigravity peer PID to stay unchanged across thought_level switch: turn1={reply1} turn2={reply2}"
            );
            ensure!(
                parse_field(&reply1, "url=") == parse_field(&reply2, "url="),
                "expected persistent HTTP MCP URL to stay unchanged across thought_level switch: turn1={reply1} turn2={reply2}"
            );
            ensure!(
                parse_field(&reply1, "auth=") == parse_field(&reply2, "auth="),
                "expected persistent HTTP MCP token to stay unchanged across thought_level switch: turn1={reply1} turn2={reply2}"
            );
            ensure!(
                reply2.contains("thinking=low"),
                "expected turn 2 to run with thought_level=low: {reply2}"
            );
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn antigravity_applies_cli_settings_default_model_on_new_sessions() -> TestResult {
    let (_bin, builder) = peers()?;
    builder
        .seed_file("workspace/.acp-antigravity-catalog", Vec::new())
        .seed_file(
            "home/.gemini/antigravity-cli/settings.json",
            br#"{"model":"Gemini 4 Neon (XHigh)"}"#.to_vec(),
        )
        .run(|case| async move {
            let ordinary = case.user().new_session().await?;
            let workspace_id = ordinary
                .snapshot()
                .await?
                .session
                .workspace_id
                .context("workspace id")?;
            let create = |title: &str| {
                let client = ordinary.client().clone();
                let title = title.to_owned();
                async move {
                    client
                        .create_session_configured(CreateSessionParams {
                            external_agent: Some(ExternalAgent::Antigravity),
                            workspace_id,
                            title,
                            parent_id: None,
                            auto_title: false,
                            profile: None,
                            prompts: None,
                        })
                        .await
                }
            };
            let model_kind = ExternalAgentOptionKind::Model;
            let thought_kind = ExternalAgentOptionKind::ThoughtLevel;
            fn current<'a>(
                options: &'a agena_domain::ExternalAgentOptions,
                kind: &ExternalAgentOptionKind,
            ) -> Option<&'a str> {
                options
                    .options
                    .iter()
                    .find(|option| &option.kind == kind)
                    .map(|option| option.current_value.as_str())
            }

            // 1. Inspecting options on a new Antigravity session applies the CLI
            //    saved model (`Gemini 4 Neon (XHigh)`) while keeping selection empty.
            let first = create("CLI default inspect").await?;
            let first_user = case.user().attach_session(first.id).await?;
            let inspected = first_user
                .client()
                .external_agent_options(first.id, None)
                .await?;
            ensure!(
                inspected.selection.is_empty(),
                "CLI default should not become a manual override: {:?}",
                inspected.selection
            );
            ensure!(current(&inspected, &model_kind) == Some("gemini-4-neon"));
            ensure!(current(&inspected, &thought_kind) == Some("xhigh"));
            let run = first_user
                .send("check options")
                .await?
                .wait_settled()
                .await?;
            run.assert_succeeded()?;
            run.assert_assistant_text("model gemini-4-neon, thinking xhigh")?;

            // 2. Updating CLI settings.json applies to subsequent new sessions
            //    even when the first prompt runs without inspecting options first.
            let settings_path = case
                .paths()
                .home
                .join(".gemini/antigravity-cli/settings.json");
            tokio::fs::write(&settings_path, r#"{"model":"Claude Opus 5.5 (Medium)"}"#).await?;

            let direct = create("CLI default direct prompt").await?;
            let direct_user = case.user().attach_session(direct.id).await?;
            let run = direct_user
                .send("check options")
                .await?
                .wait_settled()
                .await?;
            run.assert_succeeded()?;
            run.assert_assistant_text("model claude-opus-5-5, thinking medium")?;
            let live = direct_user
                .snapshot()
                .await?
                .execution
                .external_agent_options
                .context("published native options")?;
            ensure!(live.selection.is_empty());
            ensure!(current(&live, &model_kind) == Some("claude-opus-5-5"));
            ensure!(current(&live, &thought_kind) == Some("medium"));

            // 3. Resuming an already-created session preserves its own model rather
            //    than overwriting it with the newer CLI settings.json value.
            let resumed = first_user
                .send("check options")
                .await?
                .wait_settled()
                .await?;
            resumed.assert_succeeded()?;
            resumed.assert_assistant_text("model gemini-4-neon, thinking xhigh")?;

            // 4. Explicit Agena option choices win over CLI settings.json on new sessions.
            let overridden_thought = create("Override thinking").await?;
            let overridden_thought_user = case.user().attach_session(overridden_thought.id).await?;
            let updated = overridden_thought_user
                .client()
                .external_agent_options(
                    overridden_thought.id,
                    Some(ExternalAgentOptionChange {
                        kind: thought_kind.clone(),
                        value: Some("low".into()),
                    }),
                )
                .await?;
            ensure!(updated.selection.get(&thought_kind).map(String::as_str) == Some("low"));
            ensure!(!updated.selection.contains_key(&model_kind));
            ensure!(current(&updated, &model_kind) == Some("claude-opus-5-5"));
            ensure!(current(&updated, &thought_kind) == Some("low"));
            let run = overridden_thought_user
                .send("check options")
                .await?
                .wait_settled()
                .await?;
            run.assert_succeeded()?;
            run.assert_assistant_text("model claude-opus-5-5, thinking low")?;

            let overridden_model = create("Override model").await?;
            let overridden_model_user = case.user().attach_session(overridden_model.id).await?;
            let updated = overridden_model_user
                .client()
                .external_agent_options(
                    overridden_model.id,
                    Some(ExternalAgentOptionChange {
                        kind: model_kind.clone(),
                        value: Some("gemini-pro-orchestrator-neon".into()),
                    }),
                )
                .await?;
            ensure!(
                updated.selection.get(&model_kind).map(String::as_str)
                    == Some("gemini-pro-orchestrator-neon")
            );
            ensure!(current(&updated, &model_kind) == Some("gemini-pro-orchestrator-neon"));
            ensure!(current(&updated, &thought_kind).is_none());
            let run = overridden_model_user
                .send("check options")
                .await?
                .wait_settled()
                .await?;
            run.assert_succeeded()?;
            run.assert_assistant_text("model gemini-pro-orchestrator-neon")?;

            ensure!(case.model().requests().is_empty());
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn antigravity_ephemeral_resume_preserves_extra_high_across_turns_and_clear() -> TestResult {
    let (_bin, builder) = peers()?;
    builder
        .seed_file("workspace/.acp-antigravity-catalog", Vec::new())
        .seed_file("workspace/.acp-ephemeral-options", Vec::new())
        .seed_file(
            "home/.gemini/antigravity-cli/settings.json",
            br#"{"model":"Gemini 4 Neon (XHigh)"}"#.to_vec(),
        )
        .run(|case| async move {
            let ordinary = case.user().new_session().await?;
            let workspace_id = ordinary
                .snapshot()
                .await?
                .session
                .workspace_id
                .context("workspace id")?;
            let created = ordinary
                .client()
                .create_session_configured(CreateSessionParams {
                    external_agent: Some(ExternalAgent::Antigravity),
                    workspace_id,
                    title: "Ephemeral resume ExtraHigh".into(),
                    parent_id: None,
                    auto_title: false,
                    profile: None,
                    prompts: None,
                })
                .await?;
            let user = case.user().attach_session(created.id).await?;
            let model_kind = ExternalAgentOptionKind::Model;
            let thought_kind = ExternalAgentOptionKind::ThoughtLevel;
            fn current<'a>(
                options: &'a agena_domain::ExternalAgentOptions,
                kind: &ExternalAgentOptionKind,
            ) -> Option<&'a str> {
                options
                    .options
                    .iter()
                    .find(|option| &option.kind == kind)
                    .map(|option| option.current_value.as_str())
            }

            // 1. Initial inspect links the native session on the control plane with
            //    Neon ExtraHigh from CLI settings.json (selection remains empty).
            let inspected = user
                .client()
                .external_agent_options(created.id, None)
                .await?;
            ensure!(inspected.selection.is_empty());
            ensure!(current(&inspected, &model_kind) == Some("gemini-4-neon"));
            ensure!(current(&inspected, &thought_kind) == Some("xhigh"));

            // 2. Turn 1 opens a fresh turn peer and runs cross-process session/resume,
            //    where real `agy` resets configOptions to `high`. Agena must restore
            //    `xhigh` instead of silently downgrading to `high`.
            let turn1 = user.send("check options").await?.wait_settled().await?;
            turn1.assert_succeeded()?;
            turn1.assert_assistant_text("model gemini-4-neon, thinking xhigh")?;
            let snap1 = user
                .snapshot()
                .await?
                .execution
                .external_agent_options
                .context("published options after turn 1")?;
            ensure!(snap1.selection.is_empty());
            ensure!(current(&snap1, &thought_kind) == Some("xhigh"));

            // 3. Turn 2 on the warm peer stays on `xhigh`.
            let turn2 = user.send("check options").await?.wait_settled().await?;
            turn2.assert_succeeded()?;
            turn2.assert_assistant_text("model gemini-4-neon, thinking xhigh")?;

            // 4. Switch thought_level to `low`, then clear it back to default:
            //    clearing must restore CLI default `xhigh` (not stale `low` or `high`).
            let lowered = user
                .client()
                .external_agent_options(
                    created.id,
                    Some(ExternalAgentOptionChange {
                        kind: thought_kind.clone(),
                        value: Some("low".into()),
                    }),
                )
                .await?;
            ensure!(current(&lowered, &thought_kind) == Some("low"));
            let cleared = user
                .client()
                .external_agent_options(
                    created.id,
                    Some(ExternalAgentOptionChange {
                        kind: thought_kind.clone(),
                        value: None,
                    }),
                )
                .await?;
            ensure!(!cleared.selection.contains_key(&thought_kind));
            ensure!(
                current(&cleared, &thought_kind) == Some("xhigh"),
                "expected clearing thought_level to restore CLI default xhigh: {:?}",
                cleared.options
            );
            ensure!(
                !case.paths().workspace.join(".acp-empty-mcp-resumes").exists(),
                "clearing thought_level on a warm Antigravity peer must not fall back to mcpServers: [] resume"
            );
            let turn3 = user.send("check options").await?.wait_settled().await?;
            turn3.assert_succeeded()?;
            turn3.assert_assistant_text("model gemini-4-neon, thinking xhigh")?;

            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn antigravity_preserves_options_and_blocks_prompt_when_model_catalog_unavailable()
-> TestResult {
    let (_bin, builder) = peers()?;
    builder
        .env("AGENA_ACP_PROMPT_IDLE_TIMEOUT_SECS", "2")
        .seed_file("workspace/.acp-antigravity-catalog", Vec::new())
        .seed_file("workspace/.acp-ephemeral-options", Vec::new())
        .seed_file(
            "home/.gemini/antigravity-cli/settings.json",
            br#"{"model":"Gemini 4 Neon (XHigh)"}"#.to_vec(),
        )
        .run(|case| async move {
            let ordinary = case.user().new_session().await?;
            let workspace_id = ordinary
                .snapshot()
                .await?
                .session
                .workspace_id
                .context("workspace id")?;
            let create = |title: &str| {
                ordinary
                    .client()
                    .create_session_configured(CreateSessionParams {
                        external_agent: Some(ExternalAgent::Antigravity),
                        workspace_id,
                        title: title.into(),
                        parent_id: None,
                        auto_title: false,
                        profile: None,
                        prompts: None,
                    })
            };
            let model_kind = ExternalAgentOptionKind::Model;
            let thought_kind = ExternalAgentOptionKind::ThoughtLevel;
            let current = |options: &agena_domain::ExternalAgentOptions,
                           kind: &ExternalAgentOptionKind| {
                options
                    .options
                    .iter()
                    .find(|option| &option.kind == kind)
                    .map(|option| option.current_value.clone())
            };

            // 1. Establish a healthy Antigravity session on Gemini 4 Neon (XHigh).
            let created = create("Outage recovery").await?;
            let user = case.user().attach_session(created.id).await?;
            let initial = user
                .client()
                .external_agent_options(created.id, None)
                .await?;
            ensure!(current(&initial, &model_kind).as_deref() == Some("gemini-4-neon"));
            ensure!(current(&initial, &thought_kind).as_deref() == Some("xhigh"));

            // 2. First turn hits prompt_inactive before external_agent_resume is saved:
            //    session options must survive the failed uncommitted turn.
            let first_timeout = user.send("stall silently").await?.wait_settled().await?;
            first_timeout.assert_failed()?;
            ensure!(user.parts().await?.iter().any(|part| part.kind == "error"
                && part.message_id == Some(first_timeout.status.message_id)
                && part.content["problem"]["code"] == "external_agent.prompt_inactive"));
            let after_first_timeout = user
                .snapshot()
                .await?
                .execution
                .external_agent_options
                .context("options preserved after first-turn prompt_inactive")?;
            ensure!(
                current(&after_first_timeout, &model_kind).as_deref() == Some("gemini-4-neon")
                    && current(&after_first_timeout, &thought_kind).as_deref() == Some("xhigh"),
                "unexpected options after first-turn timeout: {:?}",
                after_first_timeout.options
            );

            // 3. Complete a healthy turn, then trigger prompt_inactive so the warm worker closes.
            let healthy = user.send("check options").await?.wait_settled().await?;
            healthy.assert_succeeded()?;
            healthy.assert_assistant_text("model gemini-4-neon, thinking xhigh")?;

            let stalled = user.send("stall silently").await?.wait_settled().await?;
            stalled.assert_failed()?;

            // 4. Simulate `agy` booting while `FetchAvailableModels` fails:
            //    `session/resume` returns only `mode` with no `model`/`thought_level`.
            let degraded_flag = case.workspace().join(".acp-degraded-model-catalog");
            tokio::fs::write(&degraded_flag, b"").await?;

            let continued = user.send("continue").await?.wait_settled().await?;
            continued.assert_failed()?;
            ensure!(
                !case
                    .workspace()
                    .join(".acp-degraded-prompt-leaked")
                    .exists(),
                "Agena must not send session/prompt into an agy peer with no loaded model catalog"
            );
            let parts = user.parts().await?;
            ensure!(
                parts.iter().any(|part| part.kind == "error"
                    && part.message_id == Some(continued.status.message_id)
                    && part.content["problem"]["code"] == "provider.connection_failed"),
                "expected retryable provider.connection_failed error, got: {parts:?}"
            );
            let preserved = user
                .snapshot()
                .await?
                .execution
                .external_agent_options
                .context("options preserved during model catalog outage")?;
            ensure!(
                current(&preserved, &model_kind).as_deref() == Some("gemini-4-neon")
                    && current(&preserved, &thought_kind).as_deref() == Some("xhigh"),
                "composer options were wiped or downgraded: {:?}",
                preserved.options
            );

            // Explicit refresh during outage fails cleanly without wiping saved options.
            ensure!(
                user.client()
                    .refresh_external_agent_options(created.id)
                    .await
                    .is_err()
            );
            let still_preserved = user
                .snapshot()
                .await?
                .execution
                .external_agent_options
                .context("options still preserved after failed refresh")?;
            ensure!(
                current(&still_preserved, &model_kind).as_deref() == Some("gemini-4-neon")
                    && current(&still_preserved, &thought_kind).as_deref() == Some("xhigh")
            );

            // Brand-new Antigravity session during outage also refuses degraded setup.
            let brand_new = create("New during outage").await?;
            let brand_new_user = case.user().attach_session(brand_new.id).await?;
            let new_failed = brand_new_user
                .send("check options")
                .await?
                .wait_settled()
                .await?;
            new_failed.assert_failed()?;
            ensure!(
                !case
                    .workspace()
                    .join(".acp-degraded-prompt-leaked")
                    .exists()
            );

            // 5. Once upstream recovers, refresh and follow-up turns resume cleanly on XHigh.
            tokio::fs::remove_file(&degraded_flag).await?;
            let refreshed = user
                .client()
                .refresh_external_agent_options(created.id)
                .await?;
            ensure!(current(&refreshed, &model_kind).as_deref() == Some("gemini-4-neon"));
            ensure!(current(&refreshed, &thought_kind).as_deref() == Some("xhigh"));

            let recovered = user.send("check options").await?.wait_settled().await?;
            recovered.assert_succeeded()?;
            recovered.assert_assistant_text("model gemini-4-neon, thinking xhigh")?;

            let new_recovered = brand_new_user
                .send("check options")
                .await?
                .wait_settled()
                .await?;
            new_recovered.assert_succeeded()?;
            new_recovered.assert_assistant_text("model gemini-4-neon, thinking xhigh")?;

            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn antigravity_fences_cancelled_tools_and_keeps_native_history() -> TestResult {
    let (_bin, builder) = peers()?;
    builder
        .run(|case| async move {
            let ordinary = case.user().new_session().await?;
            let resource = ordinary.snapshot().await?.session;
            ensure!(resource.external_agent.is_none());
            case.model()
                .expect(RequestMatch::user_text("ordinary model route"))
                .reply(Reply::text("ordinary model route reply"));
            let ordinary_run = ordinary
                .send("ordinary model route")
                .await?
                .wait_settled()
                .await?;
            ordinary_run.assert_succeeded()?;
            ordinary_run.assert_assistant_text("ordinary model route reply")?;
            let created = ordinary
                .client()
                .create_session_configured(CreateSessionParams {
                    external_agent: Some(ExternalAgent::Antigravity),
                    workspace_id: resource.workspace_id.context("workspace id")?,
                    title: "Antigravity ACP".into(),
                    parent_id: None,
                    auto_title: true,
                    profile: None,
                    prompts: None,
                })
                .await?;
            ensure!(created.external_agent == Some(ExternalAgent::Antigravity));
            let user = case.user().attach_session(created.id).await?;
            let path = case.workspace().join("acp-input.txt");
            read_policy(&user, path.clone(), "readonly").await?;
            let run = user.send("read fixture").await?.wait_settled().await?;
            run.assert_succeeded()?;
            run.assert_text_contains("MCP returned the file contents")?;
            ensure!(
                run.parts
                    .iter()
                    .any(|part| part.kind == "tool_call" && part.state == "completed")
            );

            let user = case.user().attach_session(created.id).await?;
            let follow_up = user.send("check resume").await?.wait_settled().await?;
            follow_up.assert_succeeded()?;
            follow_up.assert_assistant_text("resumed")?;

            read_policy(&user, path, "deny").await?;
            let blocked = user.send("deny fixture").await?.wait_settled().await?;
            blocked.assert_succeeded()?;
            blocked.assert_assistant_text("MCP blocked by Agena policy")?;

            let running = user.send("cancel this").await?;
            running
                .wait_text_contains("waiting for cancellation")
                .await?;
            running.cancel().await?;
            let cancelled = running.wait_settled().await?;
            cancelled.assert_cancelled()?;
            ensure!(cancelled.parts.iter().any(|part| part.kind == "tool_call"
                && part.content["name"] == "Antigravity · Wait natively"
                && part.state == "failed"));
            ensure!(
                case.workspace().join(".acp-cancelled").is_file(),
                "ACP did not receive cancellation"
            );
            let url = tokio::fs::read_to_string(case.workspace().join(".acp-cancel-url")).await?;
            let endpoint = url
                .strip_prefix("http://")
                .and_then(|url| url.strip_suffix("/mcp"))
                .context("fixture MCP endpoint")?;
            let closed = tokio::time::timeout(
                Duration::from_secs(1),
                tokio::net::TcpStream::connect(endpoint),
            )
            .await;
            ensure!(
                !matches!(closed, Ok(Ok(_))),
                "MCP listener outlived its turn"
            );

            let user = case.user().attach_session(created.id).await?;
            let recovered = user
                .send("continue after cancellation")
                .await?
                .wait_settled()
                .await?;
            recovered.assert_succeeded()?;
            recovered.assert_text_contains("continued after cancellation")?;
            ensure!(!recovered.parts.iter().any(|part| part.kind == "notice"
                && part.content["kind"] == "external_agent_context_reset"));

            let next = user.send("check resume").await?.wait_settled().await?;
            next.assert_succeeded()?;
            next.assert_assistant_text("resumed")?;
            user.client().clear_session(user.id(), true).await?;
            let cleared = user.send("check clear").await?.wait_settled().await?;
            cleared.assert_succeeded()?;
            cleared.assert_assistant_text("cleared")?;
            ensure!(
                case.model().requests().len() == 1,
                "external session used an Agena model provider"
            );
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_code_loads_sessions_and_projects_native_tools_and_composer_input() -> TestResult {
    let (_bin, builder) = peers()?;
    builder
        .run(|case| async move {
            let workspace = case
                .workspace()
                .to_str()
                .context("non-UTF-8 fixture location")?;
            let created = case
                .run_cli([
                    "sessions",
                    "create",
                    "--workspace",
                    workspace,
                    "--external-agent",
                    "antigravity",
                ])
                .await?;
            let state: Value = serde_json::from_str(&created.require_success()?.stdout)?;
            ensure!(
                state["session"]["external_agent"] == "antigravity",
                "{state}"
            );
            let id = state["session"]["id"]
                .as_i64()
                .context("created session id")?;
            let user = case.user().attach_session(id).await?;
            let options = user.client().external_agent_options(id, None).await?;
            ensure!(options.options.len() == 3 && options.selection.is_empty());
            ensure!(case.workspace().join(".acp-options-inspected").exists());
            let pending = user.send("check permission").await?;
            let request = pending.wait_user_input().await?;
            pending
                .wait_text_contains("claude-agent-acp started")
                .await?;
            let native_tool = |part: &&agena_api::part::PartResource| {
                part.kind == "tool_call"
                    && part.content["name"] == "Claude Code · Read fixture natively"
            };
            ensure!(
                user.parts()
                    .await?
                    .iter()
                    .filter(native_tool)
                    .any(|part| part.state == "running")
            );
            request
                .answer(BTreeMap::from([("0".into(), vec!["Allow".into()])]))
                .await?;
            let run = pending.wait_settled().await?;
            run.assert_succeeded()?;
            run.assert_text_contains("native permission accepted")?;
            let mut native = run.parts.iter().filter(native_tool);
            let part = native.next().context("native tool in the transcript")?;
            ensure!(native.next().is_none() && part.state == "completed");
            let output = user
                .client()
                .session_tool_detail(user.id(), part.part_id, ToolDetailSection::Output)
                .await?;
            ensure!(
                output.value["payload"]["text"] == "native stdout",
                "{}",
                output.value
            );

            let loaded = user.send("check load").await?.wait_settled().await?;
            loaded.assert_succeeded()?;
            loaded.assert_assistant_text("loaded")?;
            ensure!(loaded.parts.iter().any(|part| part.kind == "notice"
                && part.content["kind"] == "external_agent_system_prompt_unavailable"));
            ensure!(!loaded.parts.iter().any(|part| part.kind == "notice"
                && part.content["kind"] == "external_agent_context_reset"));
            read_policy(&user, case.workspace().join("acp-input.txt"), "readonly").await?;
            let mcp = user.send("read fixture").await?.wait_settled().await?;
            mcp.assert_succeeded()?;
            mcp.assert_assistant_text("MCP returned the file contents")?;
            let tool_names = mcp
                .parts
                .iter()
                .filter(|part| part.kind == "tool_call")
                .filter_map(|part| part.content["name"].as_str())
                .collect::<Vec<_>>();
            ensure!(
                tool_names == ["tools_help", "agena.fs.read"],
                "unexpected MCP tool calls: {tool_names:?}"
            );

            read_policy(&user, case.workspace().join("acp-image.png"), "readonly").await?;
            let rich = user
                .send_document(composer()?, Default::default())
                .await?
                .wait_settled()
                .await?;
            rich.assert_succeeded()?;
            rich.assert_assistant_text("image and references received")?;

            let image = user.send("check tool image").await?.wait_settled().await?;
            image.assert_succeeded()?;
            image.assert_assistant_text("MCP returned the image")?;
            read_policy(&user, case.workspace().join("acp-image.png"), "deny").await?;
            let denied = user.send("deny tool image").await?.wait_settled().await?;
            denied.assert_succeeded()?;
            denied.assert_assistant_text("MCP blocked the image")?;
            read_policy(&user, case.workspace().join("acp-image.png"), "readonly").await?;

            tokio::fs::write(case.workspace().join(".acp-no-image"), "").await?;
            let unsupported = user
                .send_document(composer()?, Default::default())
                .await?
                .wait_settled()
                .await?;
            unsupported.assert_failed()?;
            ensure!(user.parts().await?.iter().any(|part| {
                part.kind == "error"
                    && part.message_id == Some(unsupported.status.message_id)
                    && part.content["message"].as_str().is_some_and(|message| {
                        message.contains("does not support image input over ACP")
                    })
            }));
            ensure!(case.model().requests().is_empty());
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_rest_parity_mode_cli_and_long_streamed_reply_succeed() -> TestResult {
    let (_bin, builder) = peers()?;
    builder
        .run(|case| async move {
            let ordinary = case.user().new_session().await?;
            let workspace_id = ordinary
                .snapshot()
                .await?
                .session
                .workspace_id
                .context("workspace id")?;
            let created = ordinary
                .client()
                .create_session_configured(CreateSessionParams {
                    external_agent: Some(ExternalAgent::Antigravity),
                    workspace_id,
                    title: "Initial ACP View".into(),
                    parent_id: None,
                    auto_title: false,
                    profile: None,
                    prompts: None,
                })
                .await?;
            let acp_id = created.id;
            let server = case.http().await;

            // GET /api/v1/acp/sessions lists ephemeral ACP views for the workspace.
            let list_resp = server
                .get(&format!("/api/v1/acp/sessions?workspace_id={workspace_id}"))
                .await?;
            ensure!(
                list_resp.status.is_success(),
                "list status {}",
                list_resp.status
            );
            let listed: Value = list_resp.json()?;
            ensure!(
                listed["items"]
                    .as_array()
                    .is_some_and(|items| items.iter().any(|item| item["id"] == acp_id)),
                "{listed}"
            );

            // PUT /api/v1/acp/sessions/{id} updates the view instead of returning 405.
            let put_resp = server
                .send_json(
                    reqwest::Method::PUT,
                    &format!("/api/v1/acp/sessions/{acp_id}"),
                    &json!({"title": "Renamed ACP View"}),
                )
                .await?;
            ensure!(
                put_resp.status.is_success(),
                "put status {}",
                put_resp.status
            );
            let updated: Value = put_resp.json()?;
            ensure!(updated["title"] == "Renamed ACP View", "{updated}");

            // DefaultBodyLimit rejects oversized /agent-work payloads with 413.
            let oversized = "x".repeat(2048);
            let limit_resp = server
                .send_json(
                    reqwest::Method::POST,
                    &format!("/api/v1/acp/sessions/{acp_id}/agent-work"),
                    &json!({"cancel_id": oversized}),
                )
                .await?;
            ensure!(
                limit_resp.status == reqwest::StatusCode::PAYLOAD_TOO_LARGE,
                "expected 413, got {}",
                limit_resp.status
            );

            // CLI --mode flag selects the advertised mode option.
            let mode_cli = case
                .run_cli([
                    "sessions",
                    "agent-options",
                    &acp_id.to_string(),
                    "--mode",
                    "default",
                ])
                .await?;
            let mode_json: Value = serde_json::from_str(&mode_cli.require_success()?.stdout)?;
            ensure!(mode_json["selection"]["mode"] == "default", "{mode_json}");

            // Streamed reply exceeding 64 KiB (80+ KiB) is preserved intact without truncation.
            let user = case.user().attach_session(acp_id).await?;
            let run = user.send("long reply").await?.wait_settled().await?;
            run.assert_succeeded()?;
            let reply_part = run
                .parts
                .iter()
                .rev()
                .find(|part| part.role == "assistant" && part.kind == "text")
                .context("long assistant text part")?;
            let mut text = Vec::new();
            user.client()
                .write_part_text(acp_id, reply_part, &mut text)
                .await?;
            let text = String::from_utf8(text)?;
            ensure!(
                text.len() > 80 * 1024 && text.contains("[00]") && text.contains("[39]"),
                "expected >80 KiB reply with all 40 chunks, got {} bytes",
                text.len()
            );
            ensure!(
                !text.contains("[ACP message truncated.]"),
                "long reply should not be truncated under the 512 KiB document cap"
            );
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn custom_generic_acp_agent_catalog_and_execution() -> TestResult {
    let host = tempfile::tempdir()?;
    let custom_bin = host.path().join("my-custom-acp");
    std::fs::write(&custom_bin, include_str!("plugins/fake_acp_custom.py"))?;
    std::fs::set_permissions(&custom_bin, std::fs::Permissions::from_mode(0o755))?;
    let state_dir = host.path().join("custom-state");
    std::fs::create_dir_all(&state_dir)?;
    let routes = host.path().join("providers.json");
    std::fs::write(
        &routes,
        serde_json::to_vec(&json!({
            "codex-custom": [
                {
                    "action": "set",
                    "providerId": "main",
                    "apiType": "openai",
                    "baseUrl": "https://custom-acp.example.invalid/v1"
                }
            ]
        }))?,
    )?;
    let custom_bin_str = custom_bin.to_string_lossy().into_owned();
    let state_dir_str = state_dir.to_string_lossy().into_owned();
    let expected_bin = custom_bin_str.clone();
    fixture()
        .configure_global(move |config| {
            config["sandbox"] = json!(false);
            config["acp"] = json!({
                "agents": {
                    "codex-custom": {
                        "name": "Codex Custom",
                        "command": custom_bin_str,
                        "args": ["--acp-stdio", "--profile", "smoke"],
                        "env": {
                            "CUSTOM_ACP_TOKEN": "custom-secret-123"
                        },
                        "client_tools": false,
                        "writable_paths": [state_dir_str]
                    },
                    "antigravity": {
                        "disabled": true
                    }
                }
            });
        })
        .env("AGENA_ACP_PROVIDERS_FILE", routes)
        .env("AGENA_TEST_NEVER_FORWARD", "must-not-leak")
        .expect_plugin("agena.fs")
        .seed_file(
            "workspace/acp-input.txt",
            b"acp callback content\n".to_vec(),
        )
        .run(move |case| async move {
            let ordinary = case.user().new_session().await?;
            let workspace_id = ordinary
                .snapshot()
                .await?
                .session
                .workspace_id
                .context("workspace id")?;
            let server = case.http().await;

            // GET /api/v1/acp/agents lists enabled built-ins + custom agents and omits env/writable_paths.
            let catalog_resp = server.get("/api/v1/acp/agents").await?;
            ensure!(
                catalog_resp.status.is_success(),
                "catalog status {}",
                catalog_resp.status
            );
            let catalog_raw = String::from_utf8_lossy(&catalog_resp.body).into_owned();
            ensure!(!catalog_raw.contains("CUSTOM_ACP_TOKEN"), "{catalog_raw}");
            ensure!(!catalog_raw.contains("custom-secret-123"), "{catalog_raw}");
            ensure!(!catalog_raw.contains("custom-state"), "{catalog_raw}");
            let catalog: Vec<agena_domain::ExternalAgentCatalogEntry> = catalog_resp.json()?;
            let ids: Vec<&str> = catalog.iter().map(|entry| entry.id.id()).collect();
            ensure!(ids == vec!["codex-custom"], "{ids:?}");
            let custom = &catalog[1];
            ensure!(
                custom.name == "Codex Custom"
                    && !custom.builtin
                    && custom.command == expected_bin
                    && custom.args == vec!["--acp-stdio", "--profile", "smoke"]
                    && custom.available == Some(true),
                "{custom:?}"
            );

            // CLI `agena sessions agent-sessions agents` returns the same dynamic catalog.
            let cli_agents = case
                .run_cli(["sessions", "agent-sessions", "agents"])
                .await?;
            let cli_catalog: Vec<agena_domain::ExternalAgentCatalogEntry> =
                serde_json::from_str(&cli_agents.require_success()?.stdout)?;
            ensure!(cli_catalog == catalog, "{cli_catalog:?} vs {catalog:?}");

            // Disabled built-in and unconfigured custom IDs are rejected on session creation.
            for rejected in ["antigravity", "unknown-acp"] {
                let resp = server
                    .send_json(
                        reqwest::Method::POST,
                        "/api/v1/acp/sessions",
                        &json!({
                            "workspace_id": workspace_id,
                            "title": "Rejected",
                            "external_agent": rejected
                        }),
                    )
                    .await?;
                ensure!(
                    !resp.status.is_success(),
                    "expected {rejected} to be rejected, got {}",
                    resp.status
                );
            }

            // Create and execute a custom ACP session via CLI + REST.
            let workspace = case.workspace().to_str().context("workspace str")?;
            let created = case
                .run_cli([
                    "sessions",
                    "create",
                    "--workspace",
                    workspace,
                    "--external-agent",
                    "codex-custom",
                ])
                .await?;
            let state: Value = serde_json::from_str(&created.require_success()?.stdout)?;
            ensure!(
                state["session"]["external_agent"] == "codex-custom",
                "{state}"
            );
            let session_id = state["session"]["id"].as_i64().context("session id")?;
            let user = case.user().attach_session(session_id).await?;

            // AGENA_ACP_PROVIDERS_FILE keyed by custom agent ID applies before opening sessions.
            let providers = user.client().external_agent_providers(session_id).await?;
            ensure!(providers.supported && providers.providers.len() == 1);
            let current = providers.providers[0]
                .current
                .as_ref()
                .context("provider route")?;
            ensure!(
                current.api_type == "openai"
                    && current.base_url == "https://custom-acp.example.invalid/v1"
            );

            // Auth inspection reports the custom agent's configured command and base_args.
            let auth = user
                .client()
                .external_agent_auth(
                    session_id,
                    agena_domain::ExternalAgentAuthAction::Inspect { terminal: true },
                )
                .await?;
            ensure!(auth.agent == ExternalAgent::Custom("codex-custom".into()));
            ensure!(auth.command.as_deref() == Some(expected_bin.as_str()));
            ensure!(auth.base_args == vec!["--acp-stdio", "--profile", "smoke"]);

            // Prompt runs pure standard ACP without vendor _meta and accesses Agena MCP tools.
            read_policy(&user, case.workspace().join("acp-input.txt"), "readonly").await?;
            let run = user.send("check custom acp").await?.wait_settled().await?;
            run.assert_succeeded()?;
            run.assert_text_contains("custom acp ok: acp callback content")?;
            ensure!(case.model().requests().is_empty());

            // Workspace index_list exposes standard ACP title/delete capabilities and supports
            // direct workspace-level set_title and delete by native_id without reopening.
            let listed = user
                .client()
                .external_agent_workspace(
                    workspace_id,
                    agena_domain::ExternalAgentWorkspaceAction::IndexList {
                        agent: ExternalAgent::Custom("codex-custom".into()),
                        cursor: None,
                        archived: agena_domain::ExternalAgentArchiveFilter::Unarchived,
                    },
                )
                .await?;
            match listed {
                agena_domain::ExternalAgentWorkspaceResult::IndexPage {
                    sessions,
                    capabilities,
                    ..
                } => {
                    ensure!(
                        capabilities.title && capabilities.delete && !capabilities.fork,
                        "{capabilities:?}"
                    );
                    ensure!(
                        sessions.len() == 1
                            && sessions[0].session.native_id == "custom-acp-session-1"
                            && sessions[0].session.title.as_deref() == Some("Initial custom title"),
                        "{sessions:?}"
                    );
                }
                other => anyhow::bail!("unexpected index_list result: {other:?}"),
            }

            let renamed = user
                .client()
                .external_agent_workspace(
                    workspace_id,
                    agena_domain::ExternalAgentWorkspaceAction::SetTitle {
                        agent: ExternalAgent::Custom("codex-custom".into()),
                        native_id: "custom-acp-session-1".into(),
                        title: "Renamed from sidebar".into(),
                    },
                )
                .await?;
            match renamed {
                agena_domain::ExternalAgentWorkspaceResult::Title { native_id, title } => {
                    ensure!(native_id == "custom-acp-session-1" && title == "Renamed from sidebar");
                }
                other => anyhow::bail!("unexpected set_title result: {other:?}"),
            }

            let deleted = user
                .client()
                .external_agent_workspace(
                    workspace_id,
                    agena_domain::ExternalAgentWorkspaceAction::Delete {
                        agent: ExternalAgent::Custom("codex-custom".into()),
                        native_id: "custom-acp-session-1".into(),
                    },
                )
                .await?;
            match deleted {
                agena_domain::ExternalAgentWorkspaceResult::Deleted { native_id } => {
                    ensure!(native_id == "custom-acp-session-1");
                }
                other => anyhow::bail!("unexpected delete result: {other:?}"),
            }

            let after_delete = user
                .client()
                .external_agent_workspace(
                    workspace_id,
                    agena_domain::ExternalAgentWorkspaceAction::IndexList {
                        agent: ExternalAgent::Custom("codex-custom".into()),
                        cursor: None,
                        archived: agena_domain::ExternalAgentArchiveFilter::Unarchived,
                    },
                )
                .await?;
            match after_delete {
                agena_domain::ExternalAgentWorkspaceResult::IndexPage { sessions, .. } => {
                    ensure!(sessions.is_empty(), "{sessions:?}");
                }
                other => anyhow::bail!("unexpected index_list after delete: {other:?}"),
            }
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn antigravity_cold_option_changes_and_refresh_avoid_empty_mcp_resumes_and_auto_approve_varied_mcp_prompts()
-> TestResult {
    let (_bin, builder) = peers()?;
    builder
        .env("AGENA_ACP_PROMPT_IDLE_TIMEOUT_SECS", "2")
        .seed_file("workspace/.acp-antigravity-catalog", Vec::new())
        .run(|case| async move {
            let ordinary = case.user().new_session().await?;
            let workspace_id = ordinary
                .snapshot()
                .await?
                .session
                .workspace_id
                .context("workspace id")?;
            let created = ordinary
                .client()
                .create_session_configured(CreateSessionParams {
                    external_agent: Some(ExternalAgent::Antigravity),
                    workspace_id,
                    title: "Antigravity cold options & MCP auto-approve".into(),
                    parent_id: None,
                    auto_title: false,
                    profile: None,
                    prompts: None,
                })
                .await?;
            let user = case.user().attach_session(created.id).await?;
            let model = ExternalAgentOptionKind::Model;
            let thought = ExternalAgentOptionKind::ThoughtLevel;
            let parse_field = |text: &str, key: &str| -> Option<String> {
                text.split_whitespace()
                    .find_map(|token| token.strip_prefix(key).map(str::to_owned))
            };

            // 1. Turn 1 establishes the warm peer and proves varied Agena MCP permission
            //    payload shapes (generic `name` + `_meta.antigravity.toolName`, and
            //    generic `name` + `Call mcp_agena_<hash>_...` title) auto-approve without
            //    surfacing a manual prompt.
            let turn1 = user
                .send("check varied agena mcp permission")
                .await?
                .wait_settled()
                .await?;
            turn1.assert_succeeded()?;
            let reply1 = turn1.assistant_text;
            ensure!(reply1.contains("model=gemini-4-neon"), "{reply1}");

            // 2. Refreshing options and clearing `Model` without CLI settings.json must keep
            //    the warm peer intact and never issue `session/resume(mcpServers: [])`.
            let refreshed = user
                .client()
                .refresh_external_agent_options(created.id)
                .await?;
            ensure!(
                refreshed
                    .options
                    .iter()
                    .any(|option| option.kind == model && option.current_value == "gemini-4-neon"),
                "{refreshed:?}"
            );
            let switched = user
                .client()
                .external_agent_options(
                    created.id,
                    Some(ExternalAgentOptionChange {
                        kind: model.clone(),
                        value: Some("claude-opus-5-5".into()),
                    }),
                )
                .await?;
            ensure!(
                switched.selection.get(&model).map(String::as_str) == Some("claude-opus-5-5"),
                "{switched:?}"
            );
            let cleared = user
                .client()
                .external_agent_options(
                    created.id,
                    Some(ExternalAgentOptionChange {
                        kind: model.clone(),
                        value: None,
                    }),
                )
                .await?;
            ensure!(!cleared.selection.contains_key(&model), "{cleared:?}");
            ensure!(
                !case.workspace().join(".acp-empty-mcp-resumes").exists(),
                "warm refresh/clear must not resume Antigravity with mcpServers: []"
            );

            // 3. Turn 2 must reuse the exact same warm PID, persistent MCP URL, and auth token.
            let turn2 = user
                .send("check varied agena mcp permission")
                .await?
                .wait_settled()
                .await?;
            turn2.assert_succeeded()?;
            let reply2 = turn2.assistant_text;
            ensure!(
                parse_field(&reply1, "pid=") == parse_field(&reply2, "pid="),
                "warm peer PID changed after refresh/clear: turn1={reply1} turn2={reply2}"
            );
            ensure!(
                parse_field(&reply1, "url=") == parse_field(&reply2, "url="),
                "persistent MCP URL changed after refresh/clear: turn1={reply1} turn2={reply2}"
            );
            ensure!(
                parse_field(&reply1, "auth=") == parse_field(&reply2, "auth="),
                "persistent MCP auth changed after refresh/clear: turn1={reply1} turn2={reply2}"
            );

            // 4. Drop the warm peer via inactivity timeout, then exercise cold model switch,
            //    cold thought_level switch, and cold refresh: none may send `mcpServers: []`
            //    resume to the established conversation.
            let stalled = user.send("stall silently").await?.wait_settled().await?;
            stalled.assert_failed()?;

            let cold_model = user
                .client()
                .external_agent_options(
                    created.id,
                    Some(ExternalAgentOptionChange {
                        kind: model.clone(),
                        value: Some("claude-opus-5-5".into()),
                    }),
                )
                .await?;
            ensure!(
                cold_model.selection.get(&model).map(String::as_str) == Some("claude-opus-5-5"),
                "{cold_model:?}"
            );
            let cold_thought = user
                .client()
                .external_agent_options(
                    created.id,
                    Some(ExternalAgentOptionChange {
                        kind: thought.clone(),
                        value: Some("low".into()),
                    }),
                )
                .await?;
            ensure!(
                cold_thought.selection.get(&thought).map(String::as_str) == Some("low"),
                "{cold_thought:?}"
            );
            let cold_refresh = user
                .client()
                .refresh_external_agent_options(created.id)
                .await?;
            ensure!(
                cold_refresh
                    .options
                    .iter()
                    .find(|option| option.kind == model)
                    .map(|option| option.current_value.as_str())
                    == Some("claude-opus-5-5")
                    && cold_refresh
                        .options
                        .iter()
                        .find(|option| option.kind == thought)
                        .map(|option| option.current_value.as_str())
                        == Some("low"),
                "cold refresh lost selected options: {:?}",
                cold_refresh.options
            );
            ensure!(
                !case.workspace().join(".acp-empty-mcp-resumes").exists(),
                "cold Antigravity option changes/refresh must not call session/resume with mcpServers: []"
            );

            // 5. Turn 3 resumes with MCP intact under the newly selected model/thought_level.
            let turn3 = user
                .send("check varied agena mcp permission")
                .await?
                .wait_settled()
                .await?;
            turn3.assert_succeeded()?;
            ensure!(
                turn3.assistant_text.contains("model=claude-opus-5-5")
                    && turn3.assistant_text.contains("thinking=low"),
                "unexpected turn 3 options: {}",
                turn3.assistant_text
            );
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn antigravity_acp_session_permissions_and_remembered_rules_survive_fork_reopen_and_restart()
-> TestResult {
    let (_bin, builder) = peers()?;
    builder
        .seed_file("workspace/.acp-antigravity-catalog", Vec::new())
        .seed_file("workspace/.acp-enable-fork", Vec::new())
        .run(|case| async move {
            let ordinary = case.user().new_session().await?;
            let workspace_id = ordinary
                .snapshot()
                .await?
                .session
                .workspace_id
                .context("workspace id")?;
            let created = ordinary
                .client()
                .create_session_configured(CreateSessionParams {
                    external_agent: Some(ExternalAgent::Antigravity),
                    workspace_id,
                    title: "ACP permission durability".into(),
                    parent_id: None,
                    auto_title: false,
                    profile: None,
                    prompts: None,
                })
                .await?;
            let user = case.user().attach_session(created.id).await?;

            // Configure an explicit ACP session permission overlay where `agena.fs.read` asks.
            user.client()
                .set_session_permission(
                    created.id,
                    serde_json::from_value(json!({
                        "tools": {
                            "default": "allow",
                            "names": { "agena.fs.read": "ask" }
                        },
                        "path": { "workspace": "readonly" }
                    }))?,
                )
                .await?;

            // Turn 1: `agena.fs.read` prompts once; reply AllowAlways with Session scope.
            let pending = user.send("read fixture").await?;
            let approval = pending.wait_permission().await?;
            approval
                .reply_permission(
                    PermissionReplyKind::AllowAlways,
                    None,
                    Some(PermissionScope::Session),
                )
                .await?;
            let turn1 = pending.wait_settled().await?;
            turn1.assert_succeeded()?;
            turn1.assert_assistant_text("MCP returned the file contents")?;

            // Turn 2: remembered session rule allows `agena.fs.read` with zero prompts.
            let turn2 = user.send("read fixture").await?.wait_settled().await?;
            turn2.assert_succeeded()?;
            turn2.assert_assistant_text("MCP returned the file contents")?;

            let ExternalAgentSessionResult::Status {
                session: Some(original_link),
                ..
            } = user
                .client()
                .external_agent_session(created.id, ExternalAgentSessionAction::Status)
                .await?
            else {
                anyhow::bail!("expected linked Antigravity session");
            };
            let original_native_id = original_link.native_id;

            let http = case.http().await;
            let rules_before_fork: Value = http
                .get("/api/v1/acp/permission-rules")
                .await?
                .require_success()?
                .json()?;
            let has_session_rule = |rules: &Value, sid: i64| {
                rules["items"].as_array().is_some_and(|items| {
                    items.iter().any(|item| {
                        item["scope"] == "session"
                            && item["session_id"] == sid
                            && item["mode"] == "allow"
                            && item["revoked_at_ms"].is_null()
                    })
                })
            };
            ensure!(
                has_session_rule(&rules_before_fork, created.id),
                "expected active session rule before fork: {rules_before_fork}"
            );

            // Fork the ACP session: both `selected_permission` and the remembered session rule
            // must carry over to the forked session without prompting again.
            let ExternalAgentSessionResult::Forked {
                session_id: forked_id,
            } = user
                .client()
                .external_agent_session(
                    created.id,
                    ExternalAgentSessionAction::Fork {
                        title: Some("Forked permissions".into()),
                        before_message_id: None,
                    },
                )
                .await?
            else {
                anyhow::bail!("expected forked Antigravity session");
            };
            let forked = case.user().attach_session(forked_id).await?;
            let forked_snapshot = forked.snapshot().await?;
            ensure!(
                forked_snapshot
                    .execution
                    .selected_permission
                    .tools
                    .as_ref()
                    .and_then(|tools| tools.names.get("agena.fs.read"))
                    == Some(&PermissionMode::Ask),
                "fork lost selected_permission overlay: {:?}",
                forked_snapshot.execution.selected_permission
            );
            let rules_after_fork: Value = http
                .get("/api/v1/acp/permission-rules")
                .await?
                .require_success()?
                .json()?;
            ensure!(
                has_session_rule(&rules_after_fork, forked_id),
                "fork lost remembered session permission rule: {rules_after_fork}"
            );
            let forked_turn = forked.send("read fixture").await?.wait_settled().await?;
            forked_turn.assert_succeeded()?;
            forked_turn.assert_assistant_text("MCP returned the file contents")?;

            let ExternalAgentSessionResult::Status {
                session: Some(forked_link),
                ..
            } = forked
                .client()
                .external_agent_session(forked_id, ExternalAgentSessionAction::Status)
                .await?
            else {
                anyhow::bail!("expected linked forked Antigravity session");
            };
            let forked_native_id = forked_link.native_id;

            // Restart the server and reopen both original and forked conversations from history:
            // persisted permissions and remembered session rules must rehydrate cleanly.
            case.restart().await?;
            let http = case.http().await;
            let ordinary_after = case.user().attach_session(ordinary.id()).await?;
            for (label, native_id) in [
                ("original", original_native_id),
                ("forked", forked_native_id),
            ] {
                let ExternalAgentWorkspaceResult::Opened {
                    session_id: reopened_id,
                } = ordinary_after
                    .client()
                    .external_agent_workspace(
                        workspace_id,
                        ExternalAgentWorkspaceAction::Open {
                            agent: ExternalAgent::Antigravity,
                            native_id,
                        },
                    )
                    .await?
                else {
                    anyhow::bail!("expected reopened {label} Antigravity view");
                };
                let reopened = case.user().attach_session(reopened_id).await?;
                let reopened_snapshot = reopened.snapshot().await?;
                ensure!(
                    reopened_snapshot
                        .execution
                        .selected_permission
                        .tools
                        .as_ref()
                        .and_then(|tools| tools.names.get("agena.fs.read"))
                        == Some(&PermissionMode::Ask),
                    "reopened {label} lost selected_permission after restart: {:?}",
                    reopened_snapshot.execution.selected_permission
                );
                let reopened_rules: Value = http
                    .get("/api/v1/acp/permission-rules")
                    .await?
                    .require_success()?
                    .json()?;
                ensure!(
                    has_session_rule(&reopened_rules, reopened_id),
                    "reopened {label} lost remembered session rule after restart: {reopened_rules}"
                );
                let post_restart_turn = reopened.send("read fixture").await?.wait_settled().await?;
                post_restart_turn.assert_succeeded()?;
                post_restart_turn.assert_assistant_text("MCP returned the file contents")?;
            }

            Ok(())
        })
        .await
}

#[tokio::test]
async fn acp_profile_runs_persistent_sessions_and_bots() -> TestResult {
    let (_bin, builder) = peers()?;
    builder
        .configure_global(|config| {
            config["profiles"] = json!({
                "agy-coder": {
                    "title": "Antigravity Coder",
                    "mode": "all",
                    "runtime": {
                        "kind": "acp",
                        "agent": "antigravity",
                        "options": {
                            "model": "deep",
                            "thought_level": "high"
                        }
                    }
                }
            });
        })
        .run(|case| async move {
            let ordinary = case.user().new_session().await?;
            let workspace_id = ordinary
                .snapshot()
                .await?
                .session
                .workspace_id
                .context("workspace id")?;
            let http = case.http().await;

            // 1. Creating a normal persistent session with an ACP profile derives external_agent automatically.
            let created: Value = http
                .send_json(
                    reqwest::Method::POST,
                    "/api/v1/sessions",
                    &json!({
                        "workspace_id": workspace_id,
                        "title": "Profile-backed ACP",
                        "profile": "agy-coder"
                    }),
                )
                .await?
                .require_success()?
                .json()?;
            let session_id = created["id"].as_i64().context("session id")?;
            ensure!(
                created["external_agent"] == "antigravity",
                "expected profile-derived external_agent: {created}"
            );
            let session = case.user().attach_session(session_id).await?;
            let turn = session.send("check options").await?.wait_settled().await?;
            turn.assert_succeeded()?;
            turn.assert_assistant_text("model deep, thinking high")?;

            // 2. Switching a non-empty ACP session back to a native profile is rejected.
            ensure!(
                ordinary
                    .client()
                    .set_session_profile(session_id, Some("main".into()))
                    .await
                    .is_err(),
                "expected non-empty backend switch to fail"
            );

            // 3. Switching an empty session Native -> ACP -> Native succeeds.
            let empty_id = ordinary.id();
            ordinary
                .client()
                .set_session_profile(empty_id, Some("agy-coder".into()))
                .await?;
            let switched_acp: Value = http
                .get(&format!("/api/v1/sessions/{empty_id}"))
                .await?
                .require_success()?
                .json()?;
            ensure!(
                switched_acp["external_agent"] == "antigravity",
                "expected empty session to switch to ACP: {switched_acp}"
            );
            ordinary
                .client()
                .set_session_profile(empty_id, Some("main".into()))
                .await?;
            let switched_native: Value = http
                .get(&format!("/api/v1/sessions/{empty_id}"))
                .await?
                .require_success()?
                .json()?;
            ensure!(
                switched_native["external_agent"].is_null(),
                "expected empty session to clear external_agent: {switched_native}"
            );

            // 4. A Bot bound to an ACP profile runs its global (workspace_id = null) session through ACP.
            let bot: Value = http
                .send_json(
                    reqwest::Method::POST,
                    "/api/v1/bots",
                    &json!({
                        "request_key": "acp-bot-1",
                        "name": "Agy Bot",
                        "agent_profile": "agy-coder"
                    }),
                )
                .await?
                .require_success()?
                .json()?;
            let bot_id = bot["id"].as_str().context("bot id")?;
            let bot_session: Value = http
                .send_bytes(
                    reqwest::Method::POST,
                    &format!("/api/v1/bots/{bot_id}/session"),
                    None,
                    vec![],
                )
                .await?
                .require_success()?
                .json()?;
            let bot_session_id = bot_session["session_id"].as_i64().context("bot session id")?;
            let bot_summary: Value = http
                .get(&format!("/api/v1/sessions/{bot_session_id}"))
                .await?
                .require_success()?
                .json()?;
            ensure!(
                bot_summary["workspace_id"].is_null()
                    && bot_summary["external_agent"] == "antigravity",
                "expected global Bot ACP session: {bot_summary}"
            );
            let bot_user = case.user().attach_session(bot_session_id).await?;
            let bot_turn = bot_user
                .send("check options")
                .await?
                .wait_settled()
                .await?;
            bot_turn.assert_succeeded()?;
            bot_turn.assert_assistant_text("model deep, thinking high")?;
            ensure!(
                case.model().requests().is_empty(),
                "ACP profile sessions and ACP bots must not call native model providers"
            );

            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_antigravity_sessions_emit_browser_notifications_across_reload() -> TestResult {
    let (_bin, builder) = peers()?;
    builder
        .builtin_plugin("agena.notifications", serde_json::Value::Null)
        .expect_plugin("agena.notifications")
        .run(|case| async move {
            let ordinary = case.user().new_session().await?;
            let workspace_id = ordinary
                .snapshot()
                .await?
                .session
                .workspace_id
                .context("workspace id")?;
            let created = ordinary
                .client()
                .create_session_configured(CreateSessionParams {
                    external_agent: Some(ExternalAgent::Antigravity),
                    workspace_id,
                    title: "Antigravity Notify".into(),
                    parent_id: None,
                    auto_title: true,
                    profile: None,
                    prompts: None,
                })
                .await?;
            ensure!(created.external_agent == Some(ExternalAgent::Antigravity));
            ensure!(
                agena_domain::is_acp_session_id(created.id),
                "expected ACP session id, got {}",
                created.id
            );

            let http = case.http().await;
            let acp_user = case.user().attach_session(created.id).await?;
            let first_run = acp_user.send("check options").await?;
            first_run.wait_settled().await?.assert_succeeded()?;
            let first_event_id = format!(
                "execution:{}:{}",
                first_run.receipt().execution_id,
                first_run.receipt().attempt_generation
            );

            tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    let payload: Value = http
                        .get("/api/v1/browser-notifications/events")
                        .await?
                        .require_success()?
                        .json()?;
                    let found = payload["notifications"].as_array().is_some_and(|items| {
                        items.iter().any(|item| {
                            item["plugin_id"] == "agena.notifications"
                                && item["session_id"] == json!(created.id)
                                && item["attention"]["id"] == json!(first_event_id)
                                && item["attention"]["kind"] == "completed"
                        })
                    });
                    if found {
                        return Ok::<_, anyhow::Error>(());
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .context("timed out waiting for ACP completion browser notification")??;

            // Reload runtime config and verify ACP notifications continue flowing on the new host.
            case.settings()
                .with_timeout(Duration::from_secs(20))
                .reload_and_wait()
                .await?;

            let second_run = acp_user.send("check resume").await?;
            second_run.wait_settled().await?.assert_succeeded()?;
            let second_event_id = format!(
                "execution:{}:{}",
                second_run.receipt().execution_id,
                second_run.receipt().attempt_generation
            );

            tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    let payload: Value = http
                        .get("/api/v1/browser-notifications/events")
                        .await?
                        .require_success()?
                        .json()?;
                    let found = payload["notifications"].as_array().is_some_and(|items| {
                        items.iter().any(|item| {
                            item["plugin_id"] == "agena.notifications"
                                && item["session_id"] == json!(created.id)
                                && item["attention"]["id"] == json!(second_event_id)
                                && item["attention"]["kind"] == "completed"
                        })
                    });
                    if found {
                        return Ok::<_, anyhow::Error>(());
                    }
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
            })
            .await
            .context("timed out waiting for post-reload ACP completion browser notification")??;

            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn acp_antigravity_exposes_native_commands_after_session_new_and_routes_goal() -> TestResult {
    let bin = tempfile::tempdir()?;
    let agy_path = bin.path().join("agy");
    std::fs::write(
        &agy_path,
        r#"#!/usr/bin/env python3
import json, sys, time

if "--agent" in sys.argv:
    sys.stderr.write("unexpected --agent override in argv: " + repr(sys.argv) + "\n")
    sys.exit(2)

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    mid = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "loadSession": True,
                    "promptCapabilities": {"image": True, "embeddedContext": True},
                    "sessionCapabilities": {"resume": {}, "close": {}, "load": {}, "list": {}},
                    "_meta": {"antigravity": {"systemPrompt": {"append": True}}},
                },
                "agentInfo": {"name": "Antigravity ACP Server", "version": "1.6.4"},
            },
        })
    elif method == "session/new":
        sid = "agy-native-cmd-session-1"
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "sessionId": sid,
                "models": {
                    "availableModels": [
                        {"modelId": "gemini-4-neon", "name": "Gemini Neon"},
                    ],
                    "currentModelId": "gemini-4-neon",
                },
                "configOptions": [
                    {
                        "id": "model",
                        "name": "Model",
                        "category": "model",
                        "type": "select",
                        "currentValue": "gemini-4-neon",
                        "options": [{"value": "gemini-4-neon", "name": "Gemini Neon"}],
                    },
                    {
                        "id": "mode",
                        "name": "Mode",
                        "category": "mode",
                        "type": "select",
                        "currentValue": "default",
                        "options": [
                            {"value": "default", "name": "Default"},
                            {"value": "plan", "name": "Plan"},
                        ],
                    },
                ],
            },
        })
        time.sleep(0.03)
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "available_commands_update",
                    "availableCommands": [
                        {"name": "goal", "description": "Run until the specified goal is completely finished."},
                        {"name": "compact", "description": "Compact the conversation now."},
                        {"name": "schedule", "description": "Run an instruction on a schedule."},
                        {"name": "browser", "description": "Invoke a browser agent for web tasks."},
                        {"name": "plan", "description": "Plan carefully before executing a task."},
                        {"name": "boost", "description": "Invoke the Boost multi-agent orchestrator."},
                        {"name": "swarm", "description": "Run a swarm of agents."},
                        {"name": "teamwork", "description": "Invoke a team of agents."},
                        {"name": "run-workflow", "description": "Run a dynamic workflow script."},
                        {"name": "usage", "description": "Show session token usage and account quota"},
                    ],
                },
            },
        })
    elif method in ("session/resume", "session/load"):
        send({
            "jsonrpc": "2.0",
            "id": mid,
            "result": {
                "models": {
                    "availableModels": [
                        {"modelId": "gemini-4-neon", "name": "Gemini Neon"},
                    ],
                    "currentModelId": "gemini-4-neon",
                },
                "configOptions": [
                    {
                        "id": "model",
                        "name": "Model",
                        "category": "model",
                        "type": "select",
                        "currentValue": "gemini-4-neon",
                        "options": [{"value": "gemini-4-neon", "name": "Gemini Neon"}],
                    },
                ],
            },
        })
    elif method == "session/close":
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif method == "session/prompt":
        sid = msg["params"]["sessionId"]
        prompt_text = " ".join(
            block.get("text", "") for block in msg["params"].get("prompt", []) if block.get("type") == "text"
        )
        send({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": sid,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": f"ECHO_PROMPT:{prompt_text}"},
                },
            },
        })
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
    elif mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
"#,
    )?;
    std::fs::set_permissions(&agy_path, std::fs::Permissions::from_mode(0o755))?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(
        std::iter::once(bin.path().to_owned()).chain(std::env::split_paths(&path)),
    )?;

    fixture()
        .configure_global(|config| config["sandbox"] = json!(false))
        .env("PATH", path)
        .run(|case| async move {
            let ordinary = case.user().new_session().await?;
            let client = ordinary.client();
            let workspace_id = ordinary
                .snapshot()
                .await?
                .session
                .workspace_id
                .context("workspace id")?;
            let created = client
                .create_session_configured(CreateSessionParams {
                    workspace_id,
                    external_agent: Some(ExternalAgent::Antigravity),
                    title: "ACP agy native commands".into(),
                    profile: None,
                    parent_id: None,
                    auto_title: false,
                    prompts: None,
                })
                .await?;

            // Opening agent options (what the composer chips do on session mount)
            // must capture and persist the trailing available_commands_update
            // without injecting `--agent agena-host`.
            let options = client.external_agent_options(created.id, None).await?;
            ensure!(
                options.preview_commands.iter().any(|c| c.name == "goal"),
                "expected /goal in preview_commands, got {:?}",
                options.preview_commands
            );

            let state = client.get_session_state(created.id).await?;
            let persisted = &state.execution.external_agent_commands;
            for required in [
                "goal",
                "compact",
                "schedule",
                "browser",
                "plan",
                "boost",
                "swarm",
                "teamwork",
                "run-workflow",
                "usage",
            ] {
                ensure!(
                    persisted.iter().any(|c| c.name == required),
                    "expected persisted command /{required}, got {persisted:?}"
                );
            }
            let goal_cmd = persisted.iter().find(|c| c.name == "goal").unwrap();
            ensure!(
                goal_cmd.argument_hint.as_deref() == Some("<goal>"),
                "expected default <goal> argument hint, got {:?}",
                goal_cmd.argument_hint
            );
            let usage_cmd = persisted.iter().find(|c| c.name == "usage").unwrap();
            ensure!(
                usage_cmd.argument_hint.is_none(),
                "expected no argument hint on /usage, got {:?}",
                usage_cmd.argument_hint
            );

            // Sending both bare `/goal ...` and qualified `/agent:usage` must reach
            // the Antigravity ACP peer verbatim as `/goal ...` and `/usage`.
            let user = case.user().attach_session(created.id).await?;
            let goal_run = user
                .send("/goal ship the release")
                .await?
                .wait_settled()
                .await?;
            goal_run.assert_succeeded()?;
            goal_run.assert_assistant_text("ECHO_PROMPT:/goal ship the release")?;

            let usage_run = user.send("/agent:usage").await?.wait_settled().await?;
            usage_run.assert_succeeded()?;
            usage_run.assert_assistant_text("ECHO_PROMPT:/usage")?;

            Ok(())
        })
        .await
}

#[tokio::test]
async fn acp_antigravity_in_place_rewind_forks_natively_and_resumes_cleanly() -> TestResult {
    let bin = tempfile::tempdir()?;
    let log_path = bin.path().join("agy_events.jsonl");
    let agy_path = bin.path().join("agy");
    std::fs::write(
        &agy_path,
        format!(
            r#"#!/usr/bin/env python3
import json, sys
from pathlib import Path

LOG = Path({log_path:?})
MODELS = {{
    "availableModels": [{{"modelId": "gemini-4-neon", "name": "Gemini Neon"}}],
    "currentModelId": "gemini-4-neon",
}}
CONFIG = [
    {{
        "id": "model",
        "name": "Model",
        "category": "model",
        "type": "select",
        "currentValue": "gemini-4-neon",
        "options": [{{"value": "gemini-4-neon", "name": "Gemini Neon"}}],
    }},
]

def record(event):
    with LOG.open("a", encoding="utf-8") as f:
        f.write(json.dumps(event) + "\n")

def send(obj):
    sys.stdout.write(json.dumps(obj) + "\n")
    sys.stdout.flush()

turn_counter = 0
session_counter = 0
for raw in sys.stdin:
    raw = raw.strip()
    if not raw:
        continue
    msg = json.loads(raw)
    mid = msg.get("id")
    method = msg.get("method")
    params = msg.get("params") or {{}}
    if method == "initialize":
        send({{
            "jsonrpc": "2.0",
            "id": mid,
            "result": {{
                "protocolVersion": 1,
                "agentCapabilities": {{
                    "loadSession": True,
                    "promptCapabilities": {{"image": True, "embeddedContext": True}},
                    "sessionCapabilities": {{"resume": {{}}, "close": {{}}, "load": {{}}, "list": {{}}, "fork": {{}}}},
                    "_meta": {{"antigravity": {{"systemPrompt": {{"append": True}}}}}},
                }},
                "agentInfo": {{"name": "Antigravity ACP Server", "version": "1.6.4"}},
            }},
        }})
    elif method == "session/new":
        session_counter += 1
        sid = f"agy-conv-{{session_counter}}"
        record({{"method": "session/new", "sessionId": sid}})
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"sessionId": sid, "models": MODELS, "configOptions": CONFIG}}}})
    elif method in ("session/resume", "session/load"):
        record({{"method": method, "sessionId": params.get("sessionId")}})
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"models": MODELS, "configOptions": CONFIG}}}})
    elif method == "session/fork":
        fork_meta = params.get("_meta", {{}}).get("jetbrains", {{}}).get("air", {{}}).get("fork", {{}})
        forked_id = "agy-conv-forked-1"
        record({{
            "method": "session/fork",
            "sessionId": params.get("sessionId"),
            "forkMessageId": fork_meta.get("messageId"),
            "forkedSessionId": forked_id,
        }})
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"sessionId": forked_id, "models": MODELS, "configOptions": CONFIG}}}})
    elif method == "session/close":
        send({{"jsonrpc": "2.0", "id": mid, "result": {{}}}})
    elif method == "session/prompt":
        turn_counter += 1
        sid = params["sessionId"]
        prompt_text = " ".join(
            block.get("text", "") for block in params.get("prompt", []) if block.get("type") == "text"
        )
        msg_id = f"step-{{turn_counter}}"
        record({{"method": "session/prompt", "sessionId": sid, "text": prompt_text, "messageId": msg_id}})
        send({{
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {{
                "sessionId": sid,
                "update": {{
                    "sessionUpdate": "agent_message_chunk",
                    "messageId": msg_id,
                    "content": {{"type": "text", "text": f"REPLY[{{sid}}]:{{prompt_text}}"}},
                }},
            }},
        }})
        send({{"jsonrpc": "2.0", "id": mid, "result": {{"stopReason": "end_turn"}}}})
    elif mid is not None:
        send({{"jsonrpc": "2.0", "id": mid, "result": {{}}}})
"#,
            log_path = log_path.to_string_lossy()
        ),
    )?;
    std::fs::set_permissions(&agy_path, std::fs::Permissions::from_mode(0o755))?;
    let path = std::env::var_os("PATH").unwrap_or_default();
    let path = std::env::join_paths(
        std::iter::once(bin.path().to_owned()).chain(std::env::split_paths(&path)),
    )?;

    fixture()
        .configure_global(|config| config["sandbox"] = json!(false))
        .env("PATH", path)
        .run(|case| async move {
            let ordinary = case.user().new_session().await?;
            let client = ordinary.client();
            let workspace_id = ordinary
                .snapshot()
                .await?
                .session
                .workspace_id
                .context("workspace id")?;
            let created = client
                .create_session_configured(CreateSessionParams {
                    workspace_id,
                    external_agent: Some(ExternalAgent::Antigravity),
                    title: "ACP agy rewind".into(),
                    profile: None,
                    parent_id: None,
                    auto_title: false,
                    prompts: None,
                })
                .await?;
            let user = case.user().attach_session(created.id).await?;

            // Turn 1 and Turn 2 on initial native conversation.
            let first_run = user.send("first prompt").await?;
            first_run.wait_settled().await?.assert_succeeded()?;
            let first_msg_id = first_run.receipt().message_id;

            let second_run = user.send("second prompt").await?;
            second_run.wait_settled().await?.assert_succeeded()?;
            let second_msg_id = second_run.receipt().message_id;

            // In-place rewind of Turn 2 must fork Antigravity natively before Turn 2
            // (using Turn 1's step messageId) so Turn 2 is removed on the native side too.
            let rewound = client
                .command(agena_api::commands::Command::RewindSession(
                    agena_api::commands::RewindSessionParams {
                        session_id: created.id,
                        at_message_id: second_msg_id,
                        expected_version: None,
                        mode: agena_api::commands::RewindMode::InPlace,
                    },
                ))
                .await?;
            ensure!(matches!(
                rewound,
                agena_api::commands::CommandResult::Execution(_)
            ));

            // Refreshing options (as the Web composer chips do after rewind) must not
            // clobber the forked link or cause external_agent.resume_unavailable.
            let _ = client.external_agent_options(created.id, None).await?;

            // Sending the replacement message must succeed and resume the forked
            // native conversation (`agy-conv-forked-1`).
            let third_run = user
                .send("replacement second prompt")
                .await?
                .wait_settled()
                .await?;
            third_run.assert_succeeded()?;
            third_run.assert_assistant_text("REPLY[agy-conv-forked-1]:replacement second prompt")?;

            let events: Vec<Value> = std::fs::read_to_string(&log_path)?
                .lines()
                .map(serde_json::from_str)
                .collect::<std::result::Result<_, _>>()?;
            let fork_event = events
                .iter()
                .find(|ev| ev["method"] == "session/fork")
                .context("expected session/fork during in-place rewind of Turn 2")?;
            ensure!(
                fork_event["forkMessageId"].as_str() == Some("step-1"),
                "expected fork at Turn 1 step-1, got {fork_event:?}"
            );

            // Rewinding Turn 1 empties history (no prior fork cursor). Refreshing options
            // and sending a brand-new message must also succeed without resume_unavailable.
            let rewound_all = client
                .command(agena_api::commands::Command::RewindSession(
                    agena_api::commands::RewindSessionParams {
                        session_id: created.id,
                        at_message_id: first_msg_id,
                        expected_version: None,
                        mode: agena_api::commands::RewindMode::InPlace,
                    },
                ))
                .await?;
            ensure!(matches!(
                rewound_all,
                agena_api::commands::CommandResult::Execution(_)
            ));
            let _ = client.external_agent_options(created.id, None).await?;
            let fresh_run = user.send("fresh start").await?.wait_settled().await?;
            fresh_run.assert_succeeded()?;

            Ok(())
        })
        .await
}

