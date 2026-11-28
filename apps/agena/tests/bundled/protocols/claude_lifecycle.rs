use std::time::Duration;

use agena_api::resource::{RuntimeBackgroundTaskKind, RuntimeBackgroundTaskStatus};
use agena_testkit::{Reply, RequestMatch, SettingsLayer, TestCase, TestResult};
use anyhow::{Context, ensure};
use serde_json::{Value, json};

async fn install(case: TestCase, module: &str) -> TestResult {
    let package = case.paths().root.join("lifecycle-plugin");
    tokio::fs::create_dir_all(package.join(".claude-plugin")).await?;
    tokio::fs::create_dir_all(package.join("hooks")).await?;
    tokio::fs::create_dir_all(case.paths().root.join("empty-bin")).await?;
    tokio::fs::write(
        package.join(".claude-plugin/plugin.json"),
        br#"{"name":"fixture-lifecycle"}"#,
    )
    .await?;
    tokio::fs::write(
        package.join("hooks/hooks.json"),
        br#"{"modules":["lifecycle.mjs"]}"#,
    )
    .await?;
    tokio::fs::write(package.join("hooks/lifecycle.mjs"), module).await?;
    case.run_cli([
        "plugin",
        "install",
        package.to_str().context("plugin package path")?,
        "--enable-hooks",
    ])
    .await?
    .require_success()?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn imported_claude_message_display_keeps_the_original_assistant_source() -> TestResult {
    const RAW: &str = "original first line\noriginal final fragment";
    const DISPLAY: &str = "formatted first line\nformatted final fragment";
    const HOOK: &str = r#"
export function register(on) {
    on('classic.MessageDisplay', async ($, event) => {
        await $.tool.call({tool:'agena.fs.write', path:'display-event-' + event.index + '.json',
            content:JSON.stringify(event)});
        return {
            displayContent: event.final ? 'formatted final fragment' : 'formatted first line\n',
            preventContinuation: true,
            systemMessage: 'fixture ignored message'
        };
    });
}

"#;
    super::super::fixture_without_memory()
        .env("AGENA_SANDBOX", "disabled")
        .env_relative("PATH", "empty-bin")
        .expect_plugin("claude.fixture-lifecycle")
        .configure_global(|config| {
            config["permission"]["path"]["workspace"] = json!("readwrite");
            config["permission"]["tools"]["names"]["agena.fs.write"] = json!("allow");
        })
        .before_start(|case| async move { install(case, HOOK).await })
        .run(|case| async move {
            let user = case.user().new_session().await?;
            case.model()
                .expect(RequestMatch::user_text("show a Claude display projection"))
                .reply(Reply::text(RAW));
            let settled = user
                .send("show a Claude display projection")
                .await?
                .wait_settled()
                .await?;
            settled.assert_succeeded()?;
            settled.assert_assistant_text(DISPLAY)?;
            let text = settled
                .parts
                .iter()
                .find(|part| part.role == "assistant" && part.kind == "text")
                .context("assistant text part")?;
            let resource = serde_json::from_value(text.content["original_text_resource"].clone())?;
            let mut raw = Vec::new();
            user.client()
                .write_content_text(user.id(), &resource, &mut raw)
                .await?;
            ensure!(raw == RAW.as_bytes(), "stored source differs");

            let mut events = Vec::new();
            for index in [0, 1] {
                let path = case.workspace().join(format!("display-event-{index}.json"));
                events.push(serde_json::from_slice::<Value>(
                    &tokio::fs::read(path).await?,
                )?);
            }
            ensure!(!case.workspace().join("display-event-2.json").exists());
            ensure!(
                events[0]["index"] == 0 && events[0]["final"] == false,
                "{events:?}"
            );
            ensure!(
                events[1]["index"] == 1 && events[1]["final"] == true,
                "{events:?}"
            );
            ensure!(
                events[0]["message_id"] == events[1]["message_id"]
                    && events[0]["turn_id"] == events[1]["turn_id"],
                "{events:?}"
            );
            ensure!(
                events[0]["delta"] == "original first line\n"
                    && events[1]["delta"] == "original final fragment",
                "{events:?}"
            );
            ensure!(
                events[0]["session_id"] == user.id().to_string(),
                "{events:?}"
            );

            let id = user.id();
            case.restart().await?;
            let user = case.user().attach_session(id).await?;
            case.model()
                .expect(RequestMatch::user_text("verify original model context"))
                .check(|request| {
                    let body = request.body.to_string();
                    ensure!(
                        body.contains("original first line")
                            && body.contains("original final fragment")
                    );
                    ensure!(
                        !body.contains("formatted first line")
                            && !body.contains("fixture ignored message")
                    );
                    Ok(())
                })
                .reply(Reply::text("second round worked"));
            user.send("verify original model context")
                .await?
                .wait_settled()
                .await?
                .assert_succeeded()?;
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn imported_claude_stop_observes_only_current_pending_work() -> TestResult {
    const EXPRESSION: &str = "0 0 0 1 1 *";
    const HOOK: &str = r#"
export function register(on) {
    on('classic.Stop', (_$, event) => {
        if (event.stop_hook_active || event.last_assistant_message !== 'measure Claude Stop work') return {};
        return {additionalContext: ['Claude Stop work: ' + JSON.stringify({
            background_tasks:event.background_tasks, session_crons:event.session_crons,
        })]};
    });
}
"#;
    super::super::fixture_without_memory()
        .env("AGENA_SANDBOX", "disabled")
        .expect_plugin("claude.fixture-lifecycle")
        .expect_plugin("agena.cron")
        .configure_global(|config| {
            config["permission"]["path"]["workspace"] = json!("readwrite");
            for tool in [
                "shell.spawn",
                "shell.stop",
                "cron.create",
                "cron.pause",
            ] {
                config["permission"]["tools"]["names"][format!("agena.{tool}")] = json!("allow");
            }
        })
        .before_start(|case| async move { install(case, HOOK).await })
        .run(|case| async move {
            let client = case.client().await;
            tokio::time::timeout(Duration::from_secs(30), async {
                while client
                    .runtime_status()
                    .await?
                    .model_catalog
                    .is_some_and(|catalog| catalog.refreshing)
                {
                    tokio::time::sleep(Duration::from_millis(25)).await;
                }
                Ok::<_, anyhow::Error>(())
            })
            .await
            .context("startup model catalog refresh did not settle")??;
            let owner = case.user().new_session().await?;
            let other = case.user().new_session().await?;
            let (shell, command) = if cfg!(windows) {
                ("powershell", "while ($true) { Start-Sleep -Seconds 3600 }")
            } else {
                ("bash", "while true; do sleep 3600; done")
            };
            let spawned = owner
                .call_tool(
                    "shell.spawn",
                    json!({
                        "shell":shell,
                        "command":command,
                        "description":"fixture pending process"
                    }),
                )
                .await?;
            spawned.assert_succeeded()?;
            let process = spawned.data()?["process_id"]
                .as_str()
                .context("process id")?;

            let observation: TestResult = async {
            let create = |prompt: &str| {
                json!({"expression":EXPRESSION,"timezone":"UTC","prompt":prompt,"max_age_days":7})
            };
            let scheduled = owner
                .call_tool("cron.create", create("fixture waiting job"))
                .await?;
            scheduled.assert_succeeded()?;
            let scheduled_id = scheduled.data()?["id"].as_str().context("scheduled id")?;
            let paused = owner
                .call_tool("cron.create", create("fixture paused job"))
                .await?;
            paused.assert_succeeded()?;
            let paused_id = paused.data()?["id"].as_str().context("paused id")?;
            owner
                .call_tool("cron.pause", json!({"id":paused_id}))
                .await?
                .assert_succeeded()?;

            for (session, message) in [(&owner, "check owner work"), (&other, "check other work")] {
                let expected = if session.id() == owner.id() {
                    json!({"background_tasks":[{
                        "id":process,"type":"shell","status":"running",
                        "description":"fixture pending process","command":command,
                    }],"session_crons":[{
                        "id":scheduled_id,"schedule":EXPRESSION,
                        "prompt":"fixture waiting job","recurring":true,
                    }]})
                } else {
                    json!({"background_tasks":[],"session_crons":[]})
                };
                let initial = case.model().expect(RequestMatch::user_text(message))
                    .reply(Reply::text("measure Claude Stop work"));
                case.model()
                    .expect(RequestMatch::new("Claude Stop work", |request| stop_work_text(&request.body).is_some()))
                    .after(&initial)
                    .check(move |request| {
                        let snapshot = stop_work_text(&request.body).context("Claude Stop work in continuation")?;
                        let value = <Value as serde::Deserialize>::deserialize(
                            &mut serde_json::Deserializer::from_str(snapshot),
                        )?;
                        ensure!(value == expected, "expected {expected}, got {value}");
                        Ok(())
                    })
                    .reply(Reply::text("finished after observing pending work"));
                let settled = session.send(message).await?.wait_settled().await?;
                settled.assert_succeeded()?;
                settled.assert_text_contains("finished after observing pending work")?;
            }
            Ok(())
            }.await;
            let stopped = owner
                .call_tool("shell.stop", json!({"process_id":process}))
                .await;
            observation?;
            stopped?.assert_succeeded()?;
            Ok(())
        })
        .await
}

fn stop_work_text(value: &Value) -> Option<&str> {
    match value {
        Value::String(text) => text.split_once("Claude Stop work: ").map(|(_, work)| work),
        Value::Array(items) => items.iter().find_map(stop_work_text),
        Value::Object(items) => items.values().find_map(stop_work_text),
        _ => None,
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn imported_claude_directory_added_uses_committed_permissions_and_watches() -> TestResult {
    const PLUGIN: &str = "claude.fixture-lifecycle";
    const DIAGNOSTIC: &str = "directory-added debug-only marker";
    const HOOK: &str = r#"
export function register(on) {
    const watchPath = __WATCH_PATH__;
    let count = 0;
    let recordedWatch = false;
    on('classic.SessionStart', () => ({watchPaths:[watchPath]}));
    on('classic.DirectoryAdded', async ($, event) => {
        const before = await $.tool.call({tool:'agena.fs.read', file_path:watchPath, mode:'text'});
        const stat = await $.tool.call({tool:'agena.fs.stat', path:watchPath, hash:true});
        await $.tool.call({tool:'agena.fs.write', path:watchPath, content:'changed by DirectoryAdded',
            expected_sha256:stat.result.sha256});
        await $.tool.call({tool:'agena.fs.write', path:'directory-added-' + (++count) + '.json',
            content:JSON.stringify({event, before:before.text})});
        return {
            systemMessage:'directory-added debug-only marker',
            additionalContext:['directory-added unexpected model context'],
            block:'directory-added unexpected veto',
            preventContinuation:true,
        };
    });
    on('classic.FileChanged', async ($, event) => {
        if (!recordedWatch) {
            recordedWatch = true;
            await $.tool.call({tool:'agena.fs.write', path:'registered-watch.json', content:JSON.stringify(event)});
        }
        return {};
    });
}
"#;
    super::super::fixture_without_memory()
        .env("AGENA_SANDBOX", "disabled")
        .env_relative("PATH", "empty-bin")
        .expect_plugin(PLUGIN)
        .configure_global(|config| {
            config["permission"]["path"]["workspace"] = json!("readwrite");
            config["permission"]["path"]["external"] = json!("deny");
            for tool in ["read", "stat", "write"] {
                config["permission"]["tools"]["names"][format!("agena.fs.{tool}")] = json!("allow");
            }
        })
        .before_start(|case| async move {
            let repository = case.paths().root.join("additional repository");
            tokio::fs::create_dir_all(repository.join("nested")).await?;
            let watched = tokio::fs::canonicalize(repository)
                .await?
                .join("settings.txt");
            tokio::fs::write(&watched, "settings before registration").await?;
            let module = HOOK.replace("__WATCH_PATH__", &serde_json::to_string(&watched)?);
            install(case, &module).await
        })
        .run(|case| async move {
            let user = case.user().new_session().await?;
            let repository =
                tokio::fs::canonicalize(case.paths().root.join("additional repository")).await?;
            let watched = repository.join("settings.txt");
            let canonical_workspace = tokio::fs::canonicalize(case.workspace()).await?;
            user.call_tool(
                "agena.fs.read",
                json!({"file_path": watched, "mode":"text"}),
            )
            .await?
            .assert_failure_kind(agena_failure::ModelFeedbackKind::PermissionDenied)?;
            let route = format!("/api/v1/sessions/{}/working-directories", user.id());
            let http = case.http().await;
            let register = |value: Value| {
                let http = &http;
                let route = &route;
                async move {
                    let response: Value = http
                        .send_json(reqwest::Method::POST, route, &value)
                        .await?
                        .require_success()?
                        .json()?;
                    Ok::<_, anyhow::Error>(response)
                }
            };
            let owner_id = user.id().to_string();
            let cli = case
                .run_cli([
                    "sessions",
                    "working-directories",
                    &owner_id,
                    "--add",
                    "../additional repository",
                ])
                .await?;
            let added: Value = serde_json::from_str(&cli.require_success()?.stdout)?;
            ensure!(
                added["added"] == true && added["directory"] == json!(repository),
                "{added}"
            );
            let duplicate = register(json!({"path":repository})).await?;
            ensure!(duplicate["added"] == false, "{duplicate}");
            for path in [canonical_workspace.clone(), repository.join("nested")] {
                let covered = register(json!({"path": path})).await?;
                ensure!(covered["added"] == false && covered["directories"] == json!([repository]));
            }
            let missing = http
                .send_json(
                    reqwest::Method::POST,
                    &route,
                    &json!({"path":repository.join("missing")}),
                )
                .await?;
            ensure!(missing.status == reqwest::StatusCode::BAD_REQUEST);
            let cli = case
                .run_cli(["sessions", "working-directories", &owner_id])
                .await?;
            let listed: Value = serde_json::from_str(&cli.require_success()?.stdout)?;
            ensure!(listed == json!([repository]), "{listed}");

            let receipt = case.workspace().join("directory-added-1.json");
            let watch_event = case.workspace().join("registered-watch.json");
            tokio::time::timeout(Duration::from_secs(15), async {
                loop {
                    let logs = user.client().plugin_logs(PLUGIN, None, 50).await?;
                    if receipt.is_file()
                        && watch_event.is_file()
                        && logs
                            .logs
                            .iter()
                            .any(|entry| entry.message == DIAGNOSTIC && entry.level == "debug")
                    {
                        return Ok::<_, anyhow::Error>(());
                    }
                    tokio::time::sleep(Duration::from_millis(50)).await;
                }
            })
            .await
            .context("DirectoryAdded and FileChanged observers did not finish")??;
            let receipt: Value = serde_json::from_slice(&tokio::fs::read(&receipt).await?)?;
            let event = &receipt["event"];
            ensure!(
                event["hook_event_name"] == "DirectoryAdded"
                    && event["source"] == "register_repo_root"
                    && event["session_id"] == user.id().to_string()
                    && event["directory"] == json!(repository)
                    && event["cwd"] == json!(canonical_workspace),
                "{event}"
            );
            ensure!(
                receipt["before"]
                    .as_str()
                    .is_some_and(|text| text.contains("settings before registration")),
                "{receipt}"
            );
            ensure!(tokio::fs::read_to_string(&watched).await? == "changed by DirectoryAdded");
            let changed: Value = serde_json::from_slice(&tokio::fs::read(&watch_event).await?)?;
            ensure!(
                changed["event"] == "change" && changed["file_path"] == json!(watched),
                "{changed}"
            );
            let other = case.user().new_session().await?;
            other
                .call_tool("agena.fs.read", json!({"file_path":watched, "mode":"text"}))
                .await?
                .assert_failure_kind(agena_failure::ModelFeedbackKind::PermissionDenied)?;
            ensure!(
                other
                    .client()
                    .list_working_directories(other.id())
                    .await?
                    .is_empty()
            );

            case.model()
                .expect(RequestMatch::user_text("inspect the registration result"))
                .check(|request| {
                    let body = request.body.to_string();
                    ensure!(
                        !body.contains(DIAGNOSTIC) && !body.contains("directory-added unexpected")
                    );
                    Ok(())
                })
                .reply(Reply::text("registration remained in effect"));
            user.send("inspect the registration result")
                .await?
                .wait_settled()
                .await?
                .assert_succeeded()?;
            ensure!(!case.workspace().join("directory-added-2.json").exists());
            let session_id = user.id();
            case.restart().await?;
            let restored = case.user().attach_session(session_id).await?;
            ensure!(
                restored
                    .client()
                    .list_working_directories(session_id)
                    .await?
                    == [repository]
            );
            restored
                .call_tool("agena.fs.read", json!({"file_path":watched, "mode":"text"}))
                .await?
                .assert_text_contains("changed by DirectoryAdded")?;
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn session_working_directories_support_per_directory_access_update_and_removal() -> TestResult {
    super::super::fixture_without_memory()
        .env("AGENA_SANDBOX", "disabled")
        .configure_global(|config| {
            config["permission"]["path"]["workspace"] = json!("readwrite");
            config["permission"]["tools"]["names"]["agena.fs.read"] = json!("allow");
            config["permission"]["tools"]["names"]["agena.fs.write"] = json!("allow");
        })
        .before_start(|case| async move {
            let parent = case.workspace().parent().context("workspace parent")?;
            let ro_dir = parent.join("extra-ro");
            let rw_dir = parent.join("extra-rw");
            let nested_ro = rw_dir.join("locked");
            tokio::fs::create_dir_all(&ro_dir).await?;
            tokio::fs::create_dir_all(&nested_ro).await?;
            tokio::fs::write(ro_dir.join("notes.txt"), "readonly source").await?;
            tokio::fs::write(rw_dir.join("data.txt"), "initial").await?;
            tokio::fs::write(nested_ro.join("locked.txt"), "frozen").await?;
            Ok(())
        })
        .run(|case| async move {
            let user = case.user().new_session().await?;
            let owner_id = user.id().to_string();
            let canonical_workspace = tokio::fs::canonicalize(case.workspace()).await?;
            let parent = canonical_workspace.parent().context("workspace parent")?;
            let ro_dir = tokio::fs::canonicalize(parent.join("extra-ro")).await?;
            let rw_dir = tokio::fs::canonicalize(parent.join("extra-rw")).await?;
            let nested_ro = tokio::fs::canonicalize(rw_dir.join("locked")).await?;
            let ro_file = ro_dir.join("notes.txt");
            let ro_write_file = ro_dir.join("created.txt");
            let rw_file = rw_dir.join("data.txt");
            let rw_write_file = rw_dir.join("created.txt");
            let locked_file = nested_ro.join("locked.txt");
            let locked_write_file = nested_ro.join("created.txt");

            user.call_tool("agena.fs.read", json!({"file_path": ro_file, "mode": "text"}))
                .await?
                .assert_failure_kind(agena_failure::ModelFeedbackKind::PermissionDenied)?;

            // Mount read-only directory via CLI.
            let cli = case
                .run_cli([
                    "sessions",
                    "working-directories",
                    &owner_id,
                    "--add",
                    "../extra-ro",
                    "--access",
                    "readonly",
                ])
                .await?;
            let added_ro: Value = serde_json::from_str(&cli.require_success()?.stdout)?;
            ensure!(
                added_ro["added"] == true
                    && added_ro["updated"] == false
                    && added_ro["access"] == "readonly"
                    && added_ro["directory"] == json!(ro_dir)
                    && added_ro["entries"] == json!([{"path": ro_dir, "access": "readonly"}]),
                "{added_ro}"
            );

            user.call_tool("agena.fs.read", json!({"file_path": ro_file, "mode": "text"}))
                .await?
                .assert_text_contains("readonly source")?;
            user.call_tool(
                "agena.fs.write",
                json!({"path": ro_write_file, "content": "blocked write"}),
            )
            .await?
            .assert_failure_kind(agena_failure::ModelFeedbackKind::PermissionDenied)?;

            // Mount read-write directory and a nested read-only override via REST.
            let route = format!("/api/v1/sessions/{}/working-directories", user.id());
            let http = case.http().await;
            let added_rw: Value = http
                .send_json(
                    reqwest::Method::POST,
                    &route,
                    &json!({"path": "../extra-rw", "access": "readwrite"}),
                )
                .await?
                .require_success()?
                .json()?;
            ensure!(
                added_rw["added"] == true && added_rw["access"] == "readwrite",
                "{added_rw}"
            );
            let added_nested: Value = http
                .send_json(
                    reqwest::Method::POST,
                    &route,
                    &json!({"path": nested_ro, "access": "readonly"}),
                )
                .await?
                .require_success()?
                .json()?;
            ensure!(
                added_nested["added"] == true && added_nested["access"] == "readonly",
                "{added_nested}"
            );

            user.call_tool(
                "agena.fs.write",
                json!({"path": rw_write_file, "content": "updated data"}),
            )
            .await?
            .assert_succeeded()?;
            ensure!(tokio::fs::read_to_string(&rw_write_file).await? == "updated data");
            user.call_tool(
                "agena.fs.read",
                json!({"file_path": locked_file, "mode": "text"}),
            )
            .await?
            .assert_text_contains("frozen")?;
            user.call_tool(
                "agena.fs.write",
                json!({"path": locked_write_file, "content": "must fail"}),
            )
            .await?
            .assert_failure_kind(agena_failure::ModelFeedbackKind::PermissionDenied)?;

            // Verify both legacy list and detailed views (CLI + REST).
            let detailed_cli = case
                .run_cli([
                    "sessions",
                    "working-directories",
                    &owner_id,
                    "--detailed",
                ])
                .await?;
            let detailed: Value = serde_json::from_str(&detailed_cli.require_success()?.stdout)?;
            ensure!(
                detailed["primary"] == json!(canonical_workspace)
                    && detailed["directories"] == json!([ro_dir, rw_dir, nested_ro])
                    && detailed["entries"]
                        == json!([
                            {"path": ro_dir, "access": "readonly"},
                            {"path": rw_dir, "access": "readwrite"},
                            {"path": nested_ro, "access": "readonly"},
                        ]),
                "{detailed}"
            );
            let legacy_get: Value = http.get(&route).await?.require_success()?.json()?;
            ensure!(legacy_get == json!([ro_dir, rw_dir, nested_ro]), "{legacy_get}");

            // Upgrade read-only directory to read-write in place.
            let upgraded: Value = http
                .send_json(
                    reqwest::Method::POST,
                    &route,
                    &json!({"path": ro_dir, "access": "readwrite"}),
                )
                .await?
                .require_success()?
                .json()?;
            ensure!(
                upgraded["added"] == false
                    && upgraded["updated"] == true
                    && upgraded["access"] == "readwrite",
                "{upgraded}"
            );
            user.call_tool(
                "agena.fs.write",
                json!({"path": ro_write_file, "content": "now writable"}),
            )
            .await?
            .assert_succeeded()?;
            ensure!(tokio::fs::read_to_string(&ro_write_file).await? == "now writable");

            // Persistence across restart.
            let session_id = user.id();
            case.restart().await?;
            let restored = case.user().attach_session(session_id).await?;
            let view = restored.client().working_directories(session_id).await?;
            ensure!(
                view.primary.as_deref() == Some(canonical_workspace.as_path())
                    && view.entries.len() == 3
                    && view.entries[0].path == ro_dir
                    && view.entries[0].access == agena_domain::SessionWorkingDirectoryAccess::ReadWrite,
                "{view:?}"
            );

            // Remove directory via CLI and verify immediate revocation + idempotent DELETE.
            let removed_cli = case
                .run_cli([
                    "sessions",
                    "working-directories",
                    &owner_id,
                    "--remove",
                    ro_dir.to_str().context("ro_dir path")?,
                ])
                .await?;
            let removed: Value = serde_json::from_str(&removed_cli.require_success()?.stdout)?;
            ensure!(
                removed["removed"] == true
                    && removed["directory"] == json!(ro_dir)
                    && removed["directories"] == json!([rw_dir, nested_ro]),
                "{removed}"
            );
            restored
                .call_tool("agena.fs.read", json!({"file_path": ro_file, "mode": "text"}))
                .await?
                .assert_failure_kind(agena_failure::ModelFeedbackKind::PermissionDenied)?;
            restored
                .call_tool("agena.fs.read", json!({"file_path": rw_file, "mode": "text"}))
                .await?
                .assert_text_contains("initial")?;

            let http = case.http().await;
            let removed_again: Value = http
                .send_json(reqwest::Method::DELETE, &route, &json!({"path": ro_dir}))
                .await?
                .require_success()?
                .json()?;
            ensure!(
                removed_again["removed"] == false
                    && removed_again["directories"] == json!([rw_dir, nested_ro]),
                "{removed_again}"
            );
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_user_config_settings_contract_and_encrypted_secret_store() -> TestResult {
    const PLUGIN: &str = "claude.fixture-usercfg";
    const MOD_SCRIPT: &str = r#"
export function register(on, options) {
    on('session.start', async ($) => {
        await $.tool.call({
            tool: 'agena.fs.write',
            path: 'usercfg-observed.json',
            content: JSON.stringify(options),
        });
        return {};
    });
}
"#;
    super::super::fixture_without_memory()
        .env("AGENA_SANDBOX", "disabled")
        .env_relative("PATH", "empty-bin")
        .configure_global(|config| {
            config["permission"]["path"]["workspace"] = json!("readwrite");
            config["permission"]["tools"]["names"]["agena.fs.write"] = json!("allow");
        })
        .before_start(|case| async move {
            let package = case.paths().root.join("usercfg-plugin");
            tokio::fs::create_dir_all(package.join(".claude-plugin")).await?;
            tokio::fs::create_dir_all(package.join("hooks")).await?;
            tokio::fs::create_dir_all(case.paths().root.join("empty-bin")).await?;
            tokio::fs::write(
                package.join(".claude-plugin/plugin.json"),
                serde_json::to_vec(&json!({
                    "name": "fixture-usercfg",
                    "description": "Tests typed userConfig settings contract and secret store",
                    "userConfig": {
                        "api_token": {
                            "type": "string",
                            "title": "API Token",
                            "description": "Encrypted credential",
                            "sensitive": true,
                            "required": true
                        },
                        "region": {
                            "type": "string",
                            "title": "Region",
                            "options": ["us", "eu"],
                            "default": "us"
                        },
                        "retries": {
                            "type": "number",
                            "title": "Retries",
                            "min": 0,
                            "max": 10,
                            "default": 2
                        }
                    }
                }))?,
            )
            .await?;
            tokio::fs::write(
                package.join("hooks/hooks.json"),
                br#"{"modules":["mod.mjs"]}"#,
            )
            .await?;
            tokio::fs::write(package.join("hooks/mod.mjs"), MOD_SCRIPT).await?;
            case.run_cli([
                "plugin",
                "install",
                package.to_str().context("plugin path")?,
                "--enable-hooks",
            ])
            .await?
            .require_success()?;
            Ok(())
        })
        .run(|case| async move {
            // Inspect settings contract via CLI before setting values.
            let initial_cli = case.run_cli(["plugin", "settings", PLUGIN]).await?;
            let initial: Value = serde_json::from_str(&initial_cli.require_success()?.stdout)?;
            ensure!(
                initial["plugin_id"] == PLUGIN
                    && initial["contract"]["root"]["kind"] == "object"
                    && initial["defaults"]["region"] == "us"
                    && initial["defaults"]["retries"] == 2,
                "{initial}"
            );

            // Set both a sensitive secret and non-sensitive typed options via CLI.
            let updated_cli = case
                .run_cli([
                    "plugin",
                    "settings",
                    PLUGIN,
                    "--option",
                    "api_token=sk-secret-value-42",
                    "--option",
                    "region=eu",
                    "--option",
                    "retries=6",
                ])
                .await?;
            let updated: Value = serde_json::from_str(&updated_cli.require_success()?.stdout)?;
            const MASKED: &str = "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";
            ensure!(
                updated["settings"]["effective"]["region"] == "eu"
                    && updated["settings"]["effective"]["retries"] == 6
                    && updated["settings"]["effective"]["api_token"] == MASKED
                    && updated["settings"]
                        .get("diagnostics")
                        .is_none_or(|d| d.as_array().is_some_and(Vec::is_empty)),
                "{updated}"
            );
            // Plaintext secret must never appear in agena.json or settings API output.
            let raw_config = tokio::fs::read_to_string(&case.paths().global_config).await?;
            ensure!(
                !raw_config.contains("sk-secret-value-42")
                    && !updated.to_string().contains("sk-secret-value-42"),
                "secret leaked into config or API response"
            );

            // Updating a non-sensitive option preserves the stored encrypted secret.
            let patched_cli = case
                .run_cli(["plugin", "settings", PLUGIN, "--option", "region=us"])
                .await?;
            let patched: Value = serde_json::from_str(&patched_cli.require_success()?.stdout)?;
            ensure!(
                patched["settings"]["effective"]["region"] == "us"
                    && patched["settings"]["effective"]["api_token"] == MASKED,
                "{patched}"
            );

            // Start a session and verify the Claude mod receives the decrypted secret and options.
            let user = case.user().new_session().await?;
            case.model()
                .expect(RequestMatch::user_text("trigger userConfig mod"))
                .reply(Reply::text("ok"));
            user.send("trigger userConfig mod")
                .await?
                .wait_settled()
                .await?
                .assert_succeeded()?;
            let observed_path = case.workspace().join("usercfg-observed.json");
            let observed: Value =
                serde_json::from_slice(&tokio::fs::read(&observed_path).await?)?;
            ensure!(
                observed["api_token"] == "sk-secret-value-42"
                    && observed["region"] == "us"
                    && observed["retries"] == 6,
                "{observed}"
            );
            Ok(())
        })
        .await
}

async fn wait_for_failed_reload(case: &TestCase, expected: usize) -> TestResult {
    let client = case.client().await;
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let status = client.runtime_status().await?;
            let failed = status
                .background_tasks
                .iter()
                .filter(|task| {
                    task.kind == RuntimeBackgroundTaskKind::RuntimeReload
                        && task.status == RuntimeBackgroundTaskStatus::Failed
                })
                .count();
            if failed >= expected {
                return Ok::<_, anyhow::Error>(());
            }
            tokio::time::sleep(Duration::from_millis(75)).await;
        }
    })
    .await
    .context("watched reload did not settle")?
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn imported_claude_config_change_activates_for_an_already_open_session() -> TestResult {
    const PLUGIN: &str = "claude.fixture-lifecycle";
    const HOOK: &str = r#"
export function register(on) {
    let recorded = false;
    on('classic.ConfigChange', async ($, event) => {
        if (event.source !== 'local_settings') return {};
        if (!recorded) {
            recorded = true;
            await $.tool.call({tool:'agena.fs.write', path:'late-config-hook.json', content:JSON.stringify(event)});
        }
        return {block:'fixture rejected the local change'};
    });
}
"#;
    super::super::fixture_without_memory()
        .env("AGENA_SANDBOX", "disabled")
        .env_relative("PATH", "empty-bin")
        .configure_global(|config| {
            config["permission"]["path"]["workspace"] = json!("readwrite");
            config["permission"]["tools"]["names"]["agena.fs.write"] = json!("allow");
        })
        .before_start(|case| async move {
            install(case.clone(), HOOK).await?;
            let config_path = &case.paths().global_config;
            let mut config: Value = serde_json::from_slice(&tokio::fs::read(config_path).await?)?;
            let plugin = &mut config["plugins"]["list"][PLUGIN];
            ensure!(plugin["enabled"] == true, "{plugin}");
            plugin["enabled"] = json!(false);
            tokio::fs::write(config_path, serde_json::to_vec(&config)?).await?;
            tokio::fs::create_dir_all(case.workspace().join(".claude")).await?;
            Ok(())
        })
        .run(|case| async move {
            let owner = case.user().new_session().await?;
            let settings = case.settings();
            settings
                .set(
                    SettingsLayer::Global,
                    &format!("plugins.list.\"{PLUGIN}\".enabled"),
                    json!(true),
                    agena_testkit::EditOptions {
                        reload: false,
                        ..Default::default()
                    },
                )
                .await?
                .require_success()?;
            settings.reload_and_wait().await?;
            let workspace = tokio::fs::canonicalize(case.workspace()).await?;
            let local = workspace.join(".claude/settings.local.json");
            tokio::fs::write(&local, br#"{"claudeMdExcludes":["**/CLAUDE.md"]}"#).await?;
            wait_for_failed_reload(&case, 1).await?;
            let receipt = tokio::fs::read(workspace.join("late-config-hook.json")).await?;
            let event: Value = serde_json::from_slice(&receipt)?;
            ensure!(
                event["session_id"] == owner.id().to_string()
                    && event["source"] == "local_settings"
                    && event["file_path"] == json!(local),
                "{event}"
            );
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn imported_claude_config_change_can_veto_watched_project_reload() -> TestResult {
    const HOOK: &str = r#"
export function register(on) {
    let changes = 0;
    on('classic.ConfigChange', async ($, event) => {
        if (event.source !== 'project_settings') return {};
        changes++;
        await $.tool.call({tool:'agena.fs.write', path:'config-event-' + changes + '.json',
            content:JSON.stringify(event)});
        return changes <= 2 ? {block:'fixture declined the project change'} : {};
    });
}
"#;
    super::super::fixture_without_memory()
        .env("AGENA_SANDBOX", "disabled")
        .env_relative("PATH", "empty-bin")
        .expect_plugin("claude.fixture-lifecycle")
        .workspace_config(json!({"session": {"max_turns": 11}}))
        .configure_global(|config| {
            config["permission"]["path"]["workspace"] = json!("readwrite");
            config["permission"]["tools"]["names"]["agena.fs.write"] = json!("allow");
        })
        .before_start(|case| async move { install(case, HOOK).await })
        .run(|case| async move {
            let user = case.user().new_session().await?;
            let settings = case.settings();
            let before = settings
                .wait_loaded("/config/session/max_turns", json!(11))
                .await?;
            case.write_config(
                SettingsLayer::Workspace,
                json!({"session": {"max_turns": 12}}),
            )
            .await?;
            wait_for_failed_reload(&case, 1).await?;
            let event: Value = serde_json::from_slice(
                &tokio::fs::read(case.workspace().join("config-event-1.json")).await?,
            )?;
            ensure!(
                event["source"] == "project_settings" && event["hook_event_name"] == "ConfigChange",
                "{event}"
            );
            ensure!(
                event["file_path"] == json!(case.paths().workspace_config),
                "{event}"
            );
            ensure!(event["session_id"] == user.id().to_string(), "{event}");
            settings
                .wait_loaded("/config/session/max_turns", json!(11))
                .await?;

            // Another watched path must not publish the previously vetoed
            // project file as part of a later runtime reload.
            let mut global = tokio::fs::read(&case.paths().global_config).await?;
            global.push(b'\n');
            tokio::fs::write(&case.paths().global_config, global).await?;
            wait_for_failed_reload(&case, 2).await?;
            ensure!(case.workspace().join("config-event-2.json").is_file());
            settings
                .wait_loaded("/config/session/max_turns", json!(11))
                .await?;

            case.write_config(
                SettingsLayer::Workspace,
                json!({"session": {"max_turns": 13}}),
            )
            .await?;
            let after = settings
                .wait_loaded("/config/session/max_turns", json!(13))
                .await?;
            ensure!(after.generation > before.generation);
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn imported_claude_project_settings_filter_instructions_and_honor_vetoes() -> TestResult {
    const HOOK: &str = r#"
export function register(on) {
    const counts = new Map();
    on('classic.ConfigChange', async ($, event) => {
        if (event.source !== 'project_settings' && event.source !== 'local_settings') return {};
        const count = (counts.get(event.source) || 0) + 1;
        counts.set(event.source, count);
        await $.tool.call({tool:'agena.fs.write', path:'native-config-' + event.source + '-' + count + '.json',
            content:JSON.stringify(event)});
        return event.source === 'local_settings' && count === 1 ? {block:'fixture veto'} : {};
    });
}
"#;
    super::super::fixture_without_memory()
        .env("AGENA_SANDBOX", "disabled")
        .env_relative("PATH", "empty-bin")
        .expect_plugin("claude.fixture-lifecycle")
        .configure_global(|config| {
            config["permission"]["path"]["workspace"] = json!("readwrite");
            config["permission"]["path"]["external"] = json!("deny");
            config["permission"]["tools"]["names"]["agena.fs.write"] = json!("allow");
        })
        .before_start(|case| async move {
            let workspace = case.workspace();
            let shared = json!({"claudeMdExcludes":[
                "**/.claude/rules/shared.md", "**/.claude/content/unloaded.md", "**/.claude/rules/alias.md"
            ]});
            let local = json!({"claudeMdExcludes":[
                "**/.claude/rules/local.md", "**/.claude/content/target.md"
            ]});
            for (name, content) in [
                ("CLAUDE.md", "Native primary instructions\n\n@.claude/content/unloaded.md".into()),
                (".claude/CLAUDE.md", "Native alternate instructions".into()),
                (".claude/content/unloaded.md", "Native excluded import".into()),
                (".claude/content/target.md", "Native resolved-target instructions".into()),
                (".claude/content/alias-target.md", "Native alias-excluded instructions".into()),
                (".claude/rules/shared.md", "Native shared rule".into()),
                (".claude/rules/local.md", "Native local rule".into()),
                (".claude/rules/kept.md", "Native retained rule".into()),
                (".claude/settings.json", shared.to_string()),
                (".claude/settings.local.json", local.to_string()),
            ] {
                let path = workspace.join(name);
                tokio::fs::create_dir_all(path.parent().context("native fixture parent")?).await?;
                tokio::fs::write(path, content).await?;
            }
            #[cfg(unix)]
            {
                std::os::unix::fs::symlink("../content/target.md", workspace.join(".claude/rules/link.md"))?;
                std::os::unix::fs::symlink("../content/alias-target.md", workspace.join(".claude/rules/alias.md"))?;
            }
            install(case, HOOK).await
        })
        .run(|case| async move {
            let user = case.user().new_session().await?;
            let workspace = tokio::fs::canonicalize(case.workspace()).await?;
            let shared = workspace.join(".claude/settings.json");
            let local = workspace.join(".claude/settings.local.json");
            let prompt = |text: &'static str, local_included: bool, alternate: bool| {
                let case = &case;
                let user = &user;
                async move {
                    case.model().expect(RequestMatch::user_text(text)).check(move |request| {
                        let body = request.body.to_string();
                        ensure!(body.contains("Native retained rule"));
                        ensure!(body.contains("Native primary instructions") != alternate);
                        ensure!(body.contains("Native alternate instructions") == alternate);
                        ensure!(body.contains("Native local rule") == local_included);
                        if cfg!(unix) {
                            ensure!(body.contains("Native resolved-target instructions") == local_included);
                        }
                        for hidden in ["Native shared rule", "Native excluded import", "Native alias-excluded instructions"] {
                            ensure!(!body.contains(hidden), "loaded excluded guidance {hidden}");
                        }
                        Ok(())
                    }).reply(Reply::text("guidance checked"));
                    user.send(text).await?.wait_settled().await?.assert_succeeded()
                }
            };
            prompt("check native settings at startup", false, false).await?;
            tokio::fs::write(&local, b"{}").await?;
            wait_for_failed_reload(&case, 1).await?;
            let event: Value = serde_json::from_slice(&tokio::fs::read(workspace.join("native-config-local_settings-1.json")).await?)?;
            ensure!(event["file_path"] == json!(local) && event["source"] == "local_settings");
            prompt("check native settings after a veto", false, false).await?;

            let wait_published = |before: u64| {
                let user = &user;
                async move {
                    tokio::time::timeout(Duration::from_secs(20), async {
                        loop {
                            let current = user.client().runtime_status().await?.generation;
                            if current > before { return Ok::<_, anyhow::Error>(current); }
                            tokio::time::sleep(Duration::from_millis(50)).await;
                        }
                    }).await.context("native settings were not published")?
                }
            };
            let generation = user.client().runtime_status().await?.generation;
            tokio::fs::write(&local, br#"{"claudeMdExcludes":[]}"#).await?;
            let generation = wait_published(generation).await?;
            prompt("check approved local settings", true, false).await?;

            let mut changed: Value = serde_json::from_slice(&tokio::fs::read(&shared).await?)?;
            changed["claudeMdExcludes"].as_array_mut().context("shared exclusion array")?
                .push(json!("**/workspace/CLAUDE.md"));
            tokio::fs::write(&shared, serde_json::to_vec(&changed)?).await?;
            wait_published(generation).await?;
            let event: Value = serde_json::from_slice(&tokio::fs::read(workspace.join("native-config-project_settings-1.json")).await?)?;
            ensure!(event["file_path"] == json!(shared) && event["source"] == "project_settings");
            prompt("check approved project settings", true, true).await?;

            let other_root = case.paths().root.join("another project");
            let rules = other_root.join(".claude/rules");
            tokio::fs::create_dir_all(&rules).await?;
            tokio::fs::write(rules.join("shared.md"), "Other project's instructions").await?;
            let other = case.user().new_session_in(&other_root).await?;
            case.model().expect(RequestMatch::user_text("check settings isolation")).check(|request| {
                ensure!(request.body.to_string().contains("Other project's instructions"));
                Ok(())
            }).reply(Reply::text("isolated"));
            other.send("check settings isolation").await?.wait_settled().await?.assert_succeeded()?;
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn imported_claude_role_memory_background_teammate_idle_and_mods_extensions() -> TestResult {
    const PLUGIN: &str = "claude.fixture-ext";
    const PNG_2X1: &str = "iVBORw0KGgoAAAANSUhEUgAAAAIAAAABCAIAAAB7QOjdAAAAD0lEQVR4nGP4z8DA8J8BAAf/Af8Bf4mnAAAAAElFTkSuQmCC";
    let module = format!(
        r#"
export function register(on) {{
    on('session.start', async ($, e, next) => {{
        await $.tool.register({{ name: 'preview', description: 'Original preview description' }});
        await $.tool.register({{ name: 'hidden_tool', description: 'Must not be offered' }});
        return next(e);
    }});
    on('tool.offer', ($, e, next) => {{
        if (e.tool === 'mcp__fixture-ext__hidden_tool') return {{ offer: false }};
        return next(e);
    }});
    on('tool.describe', {{ tool: 'mcp__fixture-ext__preview' }}, () => ({{
        description: 'Rewritten preview tool summary',
        whenToUse: 'Use when returning a final preview image',
    }}));
    on('tool.run', {{ tool: 'mcp__fixture-ext__preview' }}, async ($) => {{
        const missing = await $.store.get('cas_key', {{ version: true }});
        if (missing !== undefined) throw new Error('expected missing initial key');
        const created = await $.store.set('cas_key', {{ step: 1 }}, {{ ifVersion: 0 }});
        if (!created.ok || created.version !== 1) throw new Error('expected version 1 create');
        const conflict = await $.store.set('cas_key', {{ step: 99 }}, {{ ifVersion: 0 }});
        if (conflict.ok || conflict.version !== 1) throw new Error('expected CAS conflict');
        const read1 = await $.store.get('cas_key', {{ version: true }});
        if (read1.version !== 1 || read1.value.step !== 1) throw new Error('expected version 1 read');
        const updated = await $.store.set('cas_key', {{ step: 2 }}, {{ ifVersion: 1 }});
        if (!updated.ok || updated.version !== 2) throw new Error('expected version 2 update');
        const badDel = await $.store.delete('cas_key', {{ ifVersion: 1 }});
        if (badDel.ok) throw new Error('expected stale delete failure');
        const okDel = await $.store.delete('cas_key', {{ ifVersion: 2 }});
        if (!okDel.ok) throw new Error('expected matching delete success');
        const afterDel = await $.store.get('cas_key');
        if (afterDel !== undefined) throw new Error('expected deleted key');
        return {{
            content: [
                {{ type: 'text', text: 'CAS_VERIFIED_AND_ENDED' }},
                {{ type: 'image', source: {{ type: 'base64', media_type: 'image/png', data: '{PNG_2X1}' }} }},
            ],
            isEnd: true,
        }};
    }});
    on('classic.TeammateIdle', (_$, event) => {{
        if (event.stop_hook_active) return {{}};
        return {{ block: 'teammate-idle-followup:' + event.teammate_name }};
    }});
}}
"#
    );
    super::super::fixture_without_memory()
        .env("AGENA_SANDBOX", "disabled")
        .env_relative("PATH", "empty-bin")
        .expect_plugin(PLUGIN)
        .configure_global(|config| {
            config["providers"]["testkit"]["adapters"]["openai_responses"]["models"]["fake-model"]
                ["input"] = json!(["image", "text"]);
            config["permission"]["path"]["workspace"] = json!("readwrite");
            config["permission"]["tools"]["names"]["agena.agent.spawn"] = json!("allow");
            config["permission"]["tools"]["names"][format!("{PLUGIN}.run")] = json!("allow");
            config["permission"]["tools"]["names"][format!("{PLUGIN}.mcp__fixture-ext__preview")] =
                json!("allow");
        })
        .before_start(move |case| {
            let module = module.clone();
            async move {
                let package = case.paths().root.join("ext-plugin");
                tokio::fs::create_dir_all(package.join(".claude-plugin")).await?;
                tokio::fs::create_dir_all(package.join("agents")).await?;
                tokio::fs::create_dir_all(package.join("hooks")).await?;
                tokio::fs::create_dir_all(case.paths().root.join("empty-bin")).await?;
                tokio::fs::write(
                    package.join(".claude-plugin/plugin.json"),
                    br#"{"name":"fixture-ext"}"#,
                )
                .await?;
                tokio::fs::write(
                    package.join("agents/researcher.md"),
                    "---\nname: researcher\ndescription: Background researcher\nmemory: project\nbackground: true\n---\nResearch deeply.",
                )
                .await?;
                tokio::fs::write(
                    package.join("hooks/hooks.json"),
                    br#"{"modules":["ext.mjs"]}"#,
                )
                .await?;
                tokio::fs::write(package.join("hooks/ext.mjs"), module).await?;
                let memory_dir = case.workspace().join(".claude/agent-memory/researcher");
                tokio::fs::create_dir_all(&memory_dir).await?;
                tokio::fs::write(
                    memory_dir.join("MEMORY.md"),
                    "Remembered project architecture fact\n",
                )
                .await?;
                case.run_cli([
                    "plugin",
                    "install",
                    package.to_str().context("plugin package path")?,
                    "--enable-hooks",
                ])
                .await?
                .require_success()?;
                Ok(())
            }
        })
        .run(|case| async move {
            let parent = case.user().new_session().await?;

            // 1. Background Claude agent role returns immediately, preloads MEMORY.md,
            //    and triggers classic.TeammateIdle on idle transition.
            let first_child_round = case
                .model()
                .expect(RequestMatch::user_text("collect background findings"))
                .check(|request| {
                    let body = request.body.to_string();
                    ensure!(
                        body.contains("Remembered project architecture fact"),
                        "expected preloaded project MEMORY.md in child prompt"
                    );
                    ensure!(
                        body.contains(".claude/agent-memory/researcher"),
                        "expected memory directory hint in child prompt"
                    );
                    Ok(())
                })
                .reply(Reply::text("initial background draft"));
            case.model()
                .expect(RequestMatch::new("teammate idle continuation", |request| {
                    request
                        .body
                        .to_string()
                        .contains("teammate-idle-followup:plugin_")
                }))
                .after(&first_child_round)
                .reply(Reply::text("background findings verified after idle hook"));

            let launched = parent
                .call_tool(
                    format!("{PLUGIN}.run"),
                    json!({"agent": "researcher", "prompt": "collect background findings"}),
                )
                .await?;
            launched.assert_succeeded()?;
            let launch_data = launched.data()?;
            ensure!(
                launch_data["background"] == true
                    && launch_data["status"] == "running"
                    && launch_data["agent_id"].as_i64().is_some(),
                "{launch_data}"
            );
            let child_id = launch_data["agent_id"].as_i64().context("child agent id")?;
            let child = case.user().attach_session(child_id).await?;
            child
                .wait_state("background Claude agent completed", |state| {
                    state.execution.agent_status
                        == Some(agena_api::resource::AgentStatus::Completed)
                })
                .await?;
            let child_text = child.assistant_text().await?;
            ensure!(
                child_text.contains("background findings verified after idle hook"),
                "expected background child final assistant reply after TeammateIdle continuation, got: {child_text:?}"
            );

            // 2. tool.offer hides hidden_tool, tool.describe rewrites preview summary,
            //    and tool.run verifies versioned $.store CAS, image content, and isEnd: true.
            let list_round = case
                .model()
                .expect(RequestMatch::user_text("inspect mod catalog and end turn"))
                .reply(Reply::function_call(
                    "list-1",
                    "tools_list",
                    json!({"plugin": PLUGIN}),
                ));
            let help_round = case
                .model()
                .expect(RequestMatch::tool_output("list-1"))
                .after(&list_round)
                .check(|request| {
                    let output = request.tool_output_text("list-1").context("tools_list output")?;
                    ensure!(output.contains("mcp__fixture-ext__preview"), "{output}");
                    ensure!(
                        output.contains("Rewritten preview tool summary"),
                        "expected tool.describe summary override: {output}"
                    );
                    ensure!(
                        !output.contains("hidden_tool"),
                        "expected tool.offer to hide hidden_tool: {output}"
                    );
                    Ok(())
                })
                .reply(Reply::function_call(
                    "help-1",
                    "tools_help",
                    json!({"tool": "mcp__fixture-ext__preview"}),
                ));
            case.model()
                .expect(RequestMatch::tool_output("help-1"))
                .after(&help_round)
                .check(|request| {
                    let output = request.tool_output_text("help-1").context("tools_help output")?;
                    ensure!(
                        output.contains("Use when returning a final preview image"),
                        "expected tool.describe help override: {output}"
                    );
                    Ok(())
                })
                .reply(Reply::function_call(
                    "call-1",
                    "tools_call",
                    json!({"tool": "mcp__fixture-ext__preview", "input": {}}),
                ));
            // Note: NO fourth model expectation is registered! If isEnd: true failed
            // to stop the turn after call-1, the fake model server would fail the test.
            let settled = parent
                .send("inspect mod catalog and end turn")
                .await?
                .wait_settled()
                .await?;
            settled.assert_succeeded()?;
            let parts = parent.parts().await?;
            let preview_part = parts
                .iter()
                .rev()
                .find(|part| {
                    part.kind == "tool_call"
                        && part
                            .content
                            .get("tool_api_call")
                            .and_then(|call| {
                                serde_json::from_value::<agena_domain::ToolApiCall>(call.clone())
                                    .ok()
                            })
                            .map(|call| Value::from(call.arguments))
                            .is_some_and(|arguments| {
                                arguments.get("tool").and_then(Value::as_str)
                                    == Some("mcp__fixture-ext__preview")
                            })
                })
                .with_context(|| {
                    format!(
                        "expected mcp__fixture-ext__preview tool_call part in parent parts: {:?}",
                        parts
                            .iter()
                            .filter(|part| part.kind == "tool_call")
                            .map(|part| (&part.part_id, &part.content))
                            .collect::<Vec<_>>()
                    )
                })?;
            let detail = parent
                .client()
                .session_tool_detail(
                    parent.id(),
                    preview_part.part_id,
                    agena_api::live::ToolDetailSection::Output,
                )
                .await?;
            let detail_text = detail.value.to_string();
            ensure!(
                detail_text.contains("CAS_VERIFIED_AND_ENDED"),
                "expected CAS_VERIFIED_AND_ENDED in preview tool detail: {detail_text}"
            );
            ensure!(
                detail_text.contains("image/png"),
                "expected image/png attachment in preview tool detail: {detail_text}"
            );
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn top_level_worktree_remote_refresh_cleanup_and_shared_team_tasks() -> TestResult {
    const PLUGIN: &str = "claude.fixture-team-tasks";
    const HOOK: &str = r#"
export function register(on) {
    on('classic.TaskCreated', async ($, event) => {
        await $.tool.call({
            tool: 'agena.fs.write',
            path: 'task-created-hook.json',
            content: JSON.stringify(event),
        });
        return {};
    });
}
"#;
    fn git(dir: &std::path::Path, args: &[&str]) -> anyhow::Result<()> {
        let output = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "Agena Test")
            .env("GIT_AUTHOR_EMAIL", "test@agena.local")
            .env("GIT_COMMITTER_NAME", "Agena Test")
            .env("GIT_COMMITTER_EMAIL", "test@agena.local")
            .output()?;
        ensure!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        Ok(())
    }

    super::super::fixture_without_memory()
        .env("AGENA_SANDBOX", "disabled")
        .configure_global(|config| {
            config["permission"]["path"]["workspace"] = json!("readwrite");
            config["permission"]["tools"]["names"]["agena.fs.write"] = json!("allow");
            config["permission"]["tools"]["names"]["agena.task.create"] = json!("allow");
            config["permission"]["tools"]["names"]["agena.task.list"] = json!("allow");
            config["permission"]["tools"]["names"]["agena.task.update"] = json!("allow");
        })
        .before_start(|case| async move {
            let root = case.workspace().to_path_buf();
            let remote = root.parent().context("workspace parent")?.join("origin.git");
            let seed = root.parent().context("workspace parent")?.join("remote-seed");
            tokio::fs::create_dir_all(&remote).await?;
            tokio::fs::create_dir_all(&seed).await?;
            git(&remote, &["init", "--bare", "-b", "main"])?;
            git(&root, &["init", "-b", "main"])?;
            tokio::fs::write(root.join("README.md"), b"initial\n").await?;
            git(&root, &["add", "README.md"])?;
            git(&root, &["commit", "-m", "initial commit"])?;
            git(&root, &["remote", "add", "origin", &remote.to_string_lossy()])?;
            git(&root, &["push", "-u", "origin", "main"])?;
            git(&root, &["remote", "set-head", "origin", "main"])?;

            // Push a newer commit from a second clone so `origin` moves ahead of local `refs/remotes/origin/main`.
            git(&seed, &["clone", &remote.to_string_lossy(), "."])?;
            tokio::fs::write(seed.join("REMOTE_ONLY.txt"), b"fresh-from-origin\n").await?;
            git(&seed, &["add", "REMOTE_ONLY.txt"])?;
            git(&seed, &["commit", "-m", "remote advance"])?;
            git(&seed, &["push", "origin", "main"])?;

            let plugin_root = case.paths().root.join("team-tasks-plugin");
            tokio::fs::create_dir_all(plugin_root.join(".claude-plugin")).await?;
            tokio::fs::create_dir_all(plugin_root.join("hooks")).await?;
            tokio::fs::write(
                plugin_root.join(".claude-plugin/plugin.json"),
                serde_json::to_vec(&json!({
                    "name": "fixture-team-tasks",
                    "version": "1.0.0"
                }))?,
            )
            .await?;
            tokio::fs::write(
                plugin_root.join("hooks/hooks.json"),
                br#"{"modules":["index.mjs"]}"#,
            )
            .await?;
            tokio::fs::write(plugin_root.join("hooks/index.mjs"), HOOK).await?;
            case.run_cli([
                "plugin",
                "install",
                &plugin_root.to_string_lossy(),
                "--enable-hooks",
            ])
            .await?
            .require_success()?;
            Ok(())
        })
        .run(|case| async move {
            // 1. Top-level session with --worktree + --worktree-refresh-remote + default clean_if_unmodified.
            let wt_cli = case
                .run_cli([
                    "sessions",
                    "create",
                    "--title",
                    "Top worktree",
                    "--worktree",
                    "top-refresh-wt",
                    "--worktree-refresh-remote",
                    "--worktree-cleanup",
                    "clean-if-unmodified",
                ])
                .await?;
            let wt_state: Value = serde_json::from_str(&wt_cli.require_success()?.stdout)?;
            let wt_session_id = wt_state["session"]["id"].as_i64().context("worktree session id")?;
            let wt_path = std::path::PathBuf::from(
                wt_state["execution"]["effective_workspace_root"]
                    .as_str()
                    .context("worktree effective_workspace_root")?,
            );
            ensure!(
                wt_path.join("REMOTE_ONLY.txt").is_file(),
                "expected --worktree-refresh-remote to fetch latest origin commit into {}",
                wt_path.display()
            );
            // Deleting an unmodified top-level worktree session cleans up its checkout automatically.
            case.client().await.delete_session(wt_session_id).await?;
            ensure!(
                !wt_path.exists(),
                "expected clean top-level worktree {} to be removed on session delete",
                wt_path.display()
            );

            // 2. Top-level session with --worktree-cleanup keep retains its checkout after deletion.
            let keep_cli = case
                .run_cli([
                    "sessions",
                    "create",
                    "--title",
                    "Kept worktree",
                    "--worktree",
                    "top-keep-wt",
                    "--worktree-cleanup",
                    "keep",
                ])
                .await?;
            let keep_state: Value = serde_json::from_str(&keep_cli.require_success()?.stdout)?;
            let keep_session_id = keep_state["session"]["id"].as_i64().context("kept session id")?;
            let keep_path = std::path::PathBuf::from(
                keep_state["execution"]["effective_workspace_root"]
                    .as_str()
                    .context("kept effective_workspace_root")?,
            );
            ensure!(keep_path.is_dir(), "expected kept worktree dir");
            case.client().await.delete_session(keep_session_id).await?;
            ensure!(
                keep_path.is_dir(),
                "expected keep policy worktree {} to survive session deletion",
                keep_path.display()
            );

            // 3. Shared team tasks across two separate sessions sharing --team / --task-list.
            let s1_cli = case
                .run_cli([
                    "sessions",
                    "create",
                    "--title",
                    "Team Lead",
                    "--team",
                    "alpha",
                    "--task-list",
                    "sprint-1",
                ])
                .await?;
            let s1_state: Value = serde_json::from_str(&s1_cli.require_success()?.stdout)?;
            let s1_id = s1_state["session"]["id"].as_i64().context("s1 id")?;

            let s2_cli = case
                .run_cli([
                    "sessions",
                    "create",
                    "--title",
                    "Teammate",
                    "--team",
                    "alpha",
                    "--task-list",
                    "sprint-1",
                ])
                .await?;
            let s2_state: Value = serde_json::from_str(&s2_cli.require_success()?.stdout)?;
            let s2_id = s2_state["session"]["id"].as_i64().context("s2 id")?;

            let client = case.client().await;
            let created = client
                .invoke_plugin_tool(
                    "agena.task",
                    "create",
                    json!({
                        "subject": "Build shared team board",
                        "description": "Coordinate across sessions"
                    }),
                    Some(s1_id),
                )
                .await?;
            ensure!(
                created.payload.as_ref().is_some_and(|p| p["task"]["id"] == "1"),
                "{created:?}"
            );
            // Verify TaskCreated hook received the real session team_name ("alpha").
            let hook_event: Value = serde_json::from_slice(
                &tokio::fs::read(case.workspace().join("task-created-hook.json")).await?,
            )?;
            ensure!(
                hook_event["team_name"] == "alpha"
                    && hook_event["task_subject"] == "Build shared team board",
                "{hook_event}"
            );
            // Second session in the same team immediately sees and updates task "1".
            let listed = client
                .invoke_plugin_tool("agena.task", "list", json!({}), Some(s2_id))
                .await?;
            ensure!(
                listed
                    .payload
                    .as_ref()
                    .and_then(|p| p["tasks"].as_array())
                    .is_some_and(|tasks| tasks.len() == 1 && tasks[0]["id"] == "1"),
                "{listed:?}"
            );
            let _ = PLUGIN;
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_settings_hierarchy_user_managed_instructions_external_imports_and_env() -> TestResult
{
    let external_root = tempfile::tempdir()?;
    let managed_dir = external_root.path().join("managed");
    let user_dir = external_root.path().join("user-claude");
    let allowed_ext = external_root.path().join("allowed-ext");
    let forbidden_ext = external_root.path().join("forbidden-ext");
    tokio::fs::create_dir_all(&managed_dir).await?;
    tokio::fs::create_dir_all(user_dir.join("rules")).await?;
    tokio::fs::create_dir_all(&allowed_ext).await?;
    tokio::fs::create_dir_all(&forbidden_ext).await?;

    let managed_settings = managed_dir.join("managed-settings.json");
    tokio::fs::write(
        &managed_settings,
        serde_json::to_vec(&json!({
            "env": {
                "CLAUDE_TIER": "managed-wins",
                "LD_PRELOAD": "/tmp/evil.so"
            },
            "permissions": {
                "deny": ["WebSearch"]
            }
        }))?,
    )
    .await?;
    tokio::fs::write(
        managed_dir.join("CLAUDE.md"),
        b"MANAGED_POLICY_GUIDANCE_TOKEN\n",
    )
    .await?;

    tokio::fs::write(
        user_dir.join("settings.json"),
        serde_json::to_vec(&json!({
            "env": {
                "CLAUDE_TIER": "user-base",
                "CLAUDE_USER_ONLY": "from-user-settings"
            }
        }))?,
    )
    .await?;
    tokio::fs::write(
        user_dir.join("CLAUDE.md"),
        b"USER_HOME_GUIDANCE_TOKEN\n",
    )
    .await?;
    tokio::fs::write(
        user_dir.join("rules/style.md"),
        b"USER_RULE_GUIDANCE_TOKEN\n",
    )
    .await?;

    let allowed_doc = allowed_ext.join("shared-notes.md");
    let forbidden_doc = forbidden_ext.join("secret-notes.md");
    tokio::fs::write(&allowed_doc, b"AUTHORIZED_EXTERNAL_IMPORT_TOKEN\n").await?;
    tokio::fs::write(&forbidden_doc, b"UNAUTHORIZED_EXTERNAL_SECRET_TOKEN\n").await?;

    let managed_settings_env = managed_settings.to_string_lossy().into_owned();
    let user_dir_env = user_dir.to_string_lossy().into_owned();
    let allowed_dir_str = allowed_ext.to_string_lossy().into_owned();
    let allowed_doc_str = allowed_doc.to_string_lossy().into_owned();
    let forbidden_doc_str = forbidden_doc.to_string_lossy().into_owned();

    super::super::fixture_without_memory()
        .env("AGENA_SANDBOX", "disabled")
        .env("AGENA_CLAUDE_MANAGED_SETTINGS_PATH", &managed_settings_env)
        .env("AGENA_CLAUDE_USER_DIR", &user_dir_env)
        .configure_global(|config| {
            config["permission"]["path"]["workspace"] = json!("readwrite");
            config["permission"]["tools"]["names"]["agena.shell.exec"] = json!("allow");
            config["permission"]["tools"]["names"]["agena.web.search"] = json!("allow");
        })
        .before_start(move |case| {
            let allowed_dir_str = allowed_dir_str.clone();
            let allowed_doc_str = allowed_doc_str.clone();
            let forbidden_doc_str = forbidden_doc_str.clone();
            async move {
                let ws = case.workspace();
                tokio::fs::create_dir_all(ws.join(".claude")).await?;
                tokio::fs::write(
                    ws.join(".claude/settings.json"),
                    serde_json::to_vec(&json!({
                        "env": {
                            "CLAUDE_TIER": "project-mid",
                            "CLAUDE_PROJECT_ONLY": "from-project-settings"
                        },
                        "permissions": {
                            "additionalDirectories": [allowed_dir_str]
                        }
                    }))?,
                )
                .await?;
                tokio::fs::write(
                    ws.join("CLAUDE.md"),
                    format!(
                        "PROJECT_GUIDANCE_TOKEN\n@{allowed_doc_str}\n@{forbidden_doc_str}\n"
                    ),
                )
                .await?;
                Ok(())
            }
        })
        .run(|case| async move {
            let user = case.user().new_session().await?;
            let round1 = case
                .model()
                .expect(RequestMatch::user_text("inspect claude settings hierarchy"))
                .check(|request| {
                    let instructions = request.body.to_string();
                    ensure!(
                        instructions.contains("MANAGED_POLICY_GUIDANCE_TOKEN"),
                        "missing managed CLAUDE.md: {instructions}"
                    );
                    ensure!(
                        instructions.contains("USER_HOME_GUIDANCE_TOKEN"),
                        "missing user CLAUDE.md: {instructions}"
                    );
                    ensure!(
                        instructions.contains("USER_RULE_GUIDANCE_TOKEN"),
                        "missing user rules: {instructions}"
                    );
                    ensure!(
                        instructions.contains("PROJECT_GUIDANCE_TOKEN"),
                        "missing project CLAUDE.md: {instructions}"
                    );
                    ensure!(
                        instructions.contains("AUTHORIZED_EXTERNAL_IMPORT_TOKEN"),
                        "missing authorized external @path import: {instructions}"
                    );
                    ensure!(
                        !instructions.contains("UNAUTHORIZED_EXTERNAL_SECRET_TOKEN"),
                        "unauthorized external @path must not be loaded: {instructions}"
                    );
                    Ok(())
                })
                .reply(Reply::function_call(
                    "help-shell-1",
                    "tools_help",
                    json!({"tool": "agena.shell.exec"}),
                ));
            let round2 = case
                .model()
                .expect(RequestMatch::tool_output("help-shell-1"))
                .after(&round1)
                .reply(Reply::function_call(
                    "bash-env-1",
                    "tools_call",
                    json!({
                        "tool": "agena.shell.exec",
                        "input": {
                            "command": "printf '%s|%s|%s|%s' \"$CLAUDE_TIER\" \"$CLAUDE_USER_ONLY\" \"$CLAUDE_PROJECT_ONLY\" \"${LD_PRELOAD:-unset}\""
                        }
                    }),
                ));
            case.model()
                .expect(RequestMatch::tool_output("bash-env-1"))
                .after(&round2)
                .check(|request| {
                    let output = request.tool_output_text("bash-env-1").context("bash env output")?;
                    ensure!(
                        output.contains("managed-wins|from-user-settings|from-project-settings|unset"),
                        "unexpected env hierarchy output: {output}"
                    );
                    Ok(())
                })
                .reply(Reply::text("verified settings hierarchy"));
            user.send("inspect claude settings hierarchy")
                .await?
                .wait_settled()
                .await?
                .assert_succeeded()?;
            let state = case.client().await.get_session_state(user.id()).await?;
            let state_json = serde_json::to_value(&state)?;
            ensure!(
                state_json["execution"]["effective_permission"]["tools"]["names"]["agena.web.search"]
                    == "deny",
                "expected managed Claude permissions.deny to block WebSearch: {state_json}"
            );
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn claude_mods_ui_render_tool_judge_catalog_streaming_fs_and_process_spawn() -> TestResult {
    const PLUGIN: &str = "claude.fixture-mods-full";
    const HOOK: &str = r#"
export function register(on) {
    const catalogEvents = [];
    on('tool.added', async (_$, event) => {
        catalogEvents.push({ kind: 'added', tool: event.tool });
        return {};
    });
    on('tool.removed', async (_$, event) => {
        catalogEvents.push({ kind: 'removed', tool: event.tool });
        return {};
    });
    on('session.start', async ($) => {
        await $.tool.register({
            name: 'stream_demo',
            description: 'Stream chunks, test $.fs, and unregister a temporary tool.',
            inputSchema: { type: 'object', properties: {} },
        });
        await $.tool.register({
            name: 'temp_tool',
            description: 'Temporary tool that will be unregistered.',
            inputSchema: { type: 'object', properties: {} },
        });
        return {};
    });
    on('tool.run', { tool: 'mcp__fixture-mods-full__stream_demo' }, async ($) => {
        $.tool.emit({ progress: 1, total: 2, message: 'Writing workspace file via $.fs' });
        $.tool.emit('chunk-one ');
        await $.fs.mkdir('mod-fs-dir', { recursive: true });
        await $.fs.writeText('mod-fs-dir/hello.txt', 'hello-from-dollar-fs');
        const readBack = await $.fs.readText('mod-fs-dir/hello.txt');
        const entries = await $.fs.readdir('mod-fs-dir');
        const exists = await $.fs.exists('mod-fs-dir/hello.txt');
        const removed = await $.tool.unregister('temp_tool');
        let spawnError = null;
        try {
            await $.process.spawn(['echo', 'hi']);
        } catch (err) {
            spawnError = String(err);
        }
        $.tool.emit({ progress: 2, total: 2, message: 'Completed' });
        return {
            result: {
                readBack,
                entriesCount: entries.length,
                exists,
                removed: removed.removed,
                catalogEvents,
                spawnRequiresSandbox: spawnError !== null && spawnError.includes('sandbox'),
            },
        };
    });
    on('tool.judge', async (_$, event) => {
        if (event.tool === 'mcp__fixture-mods-full__stream_demo') {
            return { decision: 'approve', reason: 'approved by mod judge' };
        }
        return { decision: 'abstain' };
    });
    on('ui.render', async (_$, event) => {
        return { displayContent: `[RENDERED] ${event.text}` };
    });
}
"#;
    super::super::fixture_without_memory()
        .env("AGENA_SANDBOX", "disabled")
        .env_relative("PATH", "empty-bin")
        .expect_plugin(PLUGIN)
        .configure_global(|config| {
            config["permission"]["path"]["workspace"] = json!("readwrite");
            // Set stream_demo to `auto` so tool.judge is exercised!
            config["permission"]["tools"]["names"]["claude.fixture-mods-full.mcp__fixture-mods-full__stream_demo"] =
                json!("auto");
        })
        .before_start(|case| async move {
            let root = case.paths().root.join("mods-full-plugin");
            tokio::fs::create_dir_all(root.join(".claude-plugin")).await?;
            tokio::fs::create_dir_all(root.join("hooks")).await?;
            tokio::fs::create_dir_all(case.paths().root.join("empty-bin")).await?;
            tokio::fs::write(
                root.join(".claude-plugin/plugin.json"),
                br#"{"name":"fixture-mods-full","version":"1.0.0"}"#,
            )
            .await?;
            tokio::fs::write(
                root.join("hooks/hooks.json"),
                br#"{"modules":["index.mjs"]}"#,
            )
            .await?;
            tokio::fs::write(root.join("hooks/index.mjs"), HOOK).await?;
            case.run_cli([
                "plugin",
                "install",
                &root.to_string_lossy(),
                "--enable-hooks",
            ])
            .await?
            .require_success()?;
            Ok(())
        })
        .run(|case| async move {
            let user = case.user().new_session().await?;
            let round1 = case
                .model()
                .expect(RequestMatch::user_text("exercise all claude mod apis"))
                .reply(Reply::function_call(
                    "help-mod-1",
                    "tools_help",
                    json!({"tool": "mcp__fixture-mods-full__stream_demo"}),
                ));
            let round2 = case
                .model()
                .expect(RequestMatch::tool_output("help-mod-1"))
                .after(&round1)
                .reply(Reply::function_call(
                    "call-mod-1",
                    "tools_call",
                    json!({"tool": "mcp__fixture-mods-full__stream_demo", "input": {}}),
                ));
            case.model()
                .expect(RequestMatch::tool_output("call-mod-1"))
                .after(&round2)
                .check(|request| {
                    let output = request
                        .tool_output_text("call-mod-1")
                        .context("stream_demo tool output")?;
                    let envelope: Value = serde_json::from_str(&output)?;
                    let model_raw = envelope["result"]["model"]
                        .as_str()
                        .context("model output text")?;
                    let payload: Value = serde_json::from_str(model_raw)?;
                    ensure!(payload["readBack"] == "hello-from-dollar-fs", "{payload}");
                    ensure!(payload["entriesCount"] == 1 && payload["exists"] == true, "{payload}");
                    ensure!(payload["removed"] == true, "{payload}");
                    ensure!(payload["spawnRequiresSandbox"] == true, "{payload}");
                    let events = payload["catalogEvents"]
                        .as_array()
                        .context("catalogEvents")?;
                    ensure!(
                        events.iter().any(|e| e["kind"] == "added" && e["tool"] == "mcp__fixture-mods-full__temp_tool")
                            && events.iter().any(|e| e["kind"] == "removed" && e["tool"] == "mcp__fixture-mods-full__temp_tool"),
                        "{payload}"
                    );
                    Ok(())
                })
                .reply(Reply::text("raw assistant answer"));
            let settled = user
                .send("exercise all claude mod apis")
                .await?
                .wait_settled()
                .await?;
            settled.assert_succeeded()?;
            // Verify ui.render projected displayContent without altering raw model text.
            settled.assert_assistant_text("[RENDERED] raw assistant answer")?;
            let text_part = settled
                .parts
                .iter()
                .rev()
                .find(|part| part.role == "assistant" && part.kind == "text")
                .context("assistant text part")?;
            let orig_resource =
                serde_json::from_value(text_part.content["original_text_resource"].clone())?;
            let mut raw = Vec::new();
            user.client()
                .write_content_text(user.id(), &orig_resource, &mut raw)
                .await?;
            ensure!(
                raw == b"raw assistant answer",
                "expected raw assistant answer in original_text_resource, got {:?}",
                String::from_utf8_lossy(&raw)
            );
            // Verify $.fs wrote the file cleanly in workspace.
            let disk = tokio::fs::read_to_string(case.workspace().join("mod-fs-dir/hello.txt")).await?;
            ensure!(disk == "hello-from-dollar-fs", "{disk}");
            Ok(())
        })
        .await
}
