use std::time::Duration;

use agena_testkit::{Reply, RequestMatch, TestResult};
use anyhow::{Context, ensure};
use base64::Engine as _;
use serde_json::json;

use super::{super::fixture_without_memory, call, user};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shell_exec_bridges_agena_tool_cli_and_preserves_permissions() -> TestResult {
    fixture_without_memory()
        .configure_global(|config| config["sandbox"] = json!(false))
        .expect_plugin("agena.shell")
        .seed_file("workspace/source.txt", b"shell bridge marker\n".to_vec())
        .run(|case| async move {
            let user = user(&case).await?;

            // 1. Discover, inspect help, invoke with inline JSON & stdin `-`, and reject shell recursion.
            let result = call(
                &user,
                "shell.exec",
                json!({
                    "command": r#"
set -e
list_out=$(agena tool list --search fs.stat --limit 1 --json)
help_text=$(agena tool fs.stat --help)
help_out=$(agena tool help fs.stat --json)
stat_flag_out=$(agena tool fs.stat --path source.txt)
stat_out=$(agena tool call fs.stat '{"path":"source.txt"}')
read_flag_out=$(agena tool fs.read --file-path source.txt --mode text --envelope)
read_out=$(printf '{"file_path":"source.txt","mode":"text"}' | agena tool call fs.read - --envelope)
set +e
agena tool call shell.exec '{"command":"echo nested"}' >/dev/null 2>&1
nested_code=$?
bad_flag_err=$(agena tool fs.stat --not-a-flag x 2>&1)
bad_flag_code=$?
set -e
printf 'LIST=%s\nHELP_TEXT=%s\nHELP=%s\nSTAT_FLAG=%s\nSTAT=%s\nREAD_FLAG=%s\nREAD=%s\nNESTED=%s\nBAD_FLAG_CODE=%s\nBAD_FLAG_ERR=%s\n' "$list_out" "$help_text" "$help_out" "$stat_flag_out" "$stat_out" "$read_flag_out" "$read_out" "$nested_code" "$bad_flag_code" "$bad_flag_err"
"#
                }),
            )
            .await?;
            let data = result.data()?;
            let output = data["output"].as_str().unwrap_or_default();
            ensure!(
                data["exit_code"] == 0,
                "shell bridge invocation failed: {data}"
            );
            ensure!(output.contains("fs.stat"), "expected fs.stat in output: {output}");
            ensure!(
                output.contains("Usage: agena tool fs.stat --path <string>")
                    && output.contains("Input: {")
                    && output.contains("path: string;"),
                "expected CLI usage and compact signature in agena tool fs.stat --help output: {output}"
            );
            ensure!(
                output.contains(&"STAT_FLAG={\"exists\":true".to_string()) || output.contains(&format!("\"size\":{}", "shell bridge marker\n".len())),
                "expected flag-based fs.stat result: {output}"
            );
            ensure!(
                output.contains("READ_FLAG=") && output.contains("shell bridge marker"),
                "expected flag-based fs.read result: {output}"
            );
            ensure!(
                output.contains("BAD_FLAG_CODE=2") && output.contains("--path"),
                "expected exit 2 with available flags hint on unknown flag: {output}"
            );
            ensure!(
                output.contains(&format!("\"size\":{}", "shell bridge marker\n".len())),
                "expected exact file size from fs.stat: {output}"
            );
            ensure!(
                output.contains("shell bridge marker"),
                "expected file text from stdin fs.read: {output}"
            );
            ensure!(
                output.contains("NESTED=4"),
                "expected exit code 4 for unsupported nested shell.exec: {output}"
            );

            // 2. Permission Ask -> Deny -> exit code 3, no file written.
            let mut policy =
                serde_json::to_value(user.snapshot().await?.execution.selected_permission)?;
            policy["tools"]["names"]["agena.fs.write"] = json!("ask");
            policy["tools"]["names"]["fs.write"] = json!("ask");
            user.client()
                .set_session_permission(user.id(), serde_json::from_value(policy)?)
                .await?;

            let write_cmd = json!({
                "command": r#"agena tool call fs.write '{"path":"bridged.txt","content":"bridged marker"}'"#,
                "timeout_ms": 1500
            });
            let denied = user.start_tool("shell.exec", write_cmd.clone()).await?;
            denied.wait_permission().await?.deny_once().await?;
            let denied = denied.wait_settled().await?;
            assert_eq!(denied.data()?["exit_code"], 3);
            let path = case.workspace().join("bridged.txt");
            ensure!(!path.exists());

            // 3. System prompt advertises `agena tool`, and cancelling while awaiting approval aborts cleanly.
            let cancel_prompt = "cancel a shell.exec bridge tool call pending approval";
            case.model()
                .expect(RequestMatch::user_text(cancel_prompt).declares_function("tools_call"))
                .check(|request| {
                    ensure!(
                        request.body["instructions"].as_str().is_some_and(|prompt| {
                            prompt.contains("Inside `shell.exec`, the `agena tool` CLI is automatically bridged")
                        }),
                        "session system prompt omitted shell tool CLI guidance"
                    );
                    Ok(())
                })
                .reply(Reply::tool_call("cancel_shell_bridge", "shell.exec", write_cmd.clone()));
            let cancelled = user.send(cancel_prompt).await?;
            cancelled.wait_permission().await?;
            cancelled.cancel().await?;
            cancelled.wait_settled().await?.assert_cancelled()?;
            ensure!(!path.exists());

            // 4. Waiting longer than `timeout_ms` during user approval pauses the shell timer.
            let approved = user.start_tool("shell.exec", write_cmd).await?;
            let permission = approved.wait_permission().await?;
            tokio::time::sleep(Duration::from_millis(2200)).await;
            permission.allow_once().await?;
            let approved = approved.wait_settled().await?;
            assert_eq!(approved.data()?["exit_code"], 0);
            assert_eq!(tokio::fs::read_to_string(&path).await?, "bridged marker");

            // 5. Standalone session tool REST API works directly against the server.
            let catalog = user.client().session_tools(user.id()).await?;
            ensure!(
                catalog["tools"]
                    .as_array()
                    .is_some_and(|tools| tools.iter().any(|t| t["name"] == "fs.stat")),
                "session tool catalog missing fs.stat: {catalog}"
            );
            let invoked = user
                .client()
                .invoke_session_tool(user.id(), "fs.stat", Some(json!({"path": "bridged.txt"})))
                .await?;
            assert_eq!(invoked["payload"]["size"], "bridged marker".len());

            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn standalone_agena_tool_cli_supports_session_and_workspace_modes() -> TestResult {
    const PASSWORD: &str = "agena-tool-cli-test-pass";
    fixture_without_memory()
        .password(PASSWORD)
        .configure_global(|config| config["sandbox"] = json!(false))
        .expect_plugin("agena.fs")
        .seed_file(
            "workspace/cli_target.txt",
            b"standalone cli marker\n".to_vec(),
        )
        .run(|case| async move {
            let user = user(&case).await?;
            let bin = env!("CARGO_BIN_EXE_agena");
            let endpoint = case.endpoint().await;
            let data_dir = case.data_dir().to_path_buf();
            let workspace = case.workspace().to_path_buf();

            let run_cli = |args: &[&str]| {
                let mut cmd = tokio::process::Command::new(bin);
                cmd.arg("--data-dir")
                    .arg(&data_dir)
                    .arg("--server")
                    .arg(&endpoint)
                    .arg("--server-password")
                    .arg(PASSWORD)
                    .args(args)
                    .env_remove("AGENA_TOOL_SOCKET")
                    .env_remove("AGENA_TOOL_TOKEN");
                async move { cmd.output().await }
            };

            // Verify clap help works cleanly without duplicate `help` subcommand panic.
            let help_cli = run_cli(&["tool", "--help"]).await?;
            ensure!(
                help_cli.status.success(),
                "agena tool --help failed: {}",
                String::from_utf8_lossy(&help_cli.stderr)
            );

            // Session-scoped mode: plugins, list, help, and call.
            let session_id = user.id().to_string();
            let plugins = run_cli(&["tool", "--session", &session_id, "plugins", "--json"]).await?;
            ensure!(
                plugins.status.success(),
                "tool plugins failed: {}",
                String::from_utf8_lossy(&plugins.stderr)
            );
            let plugins_json: serde_json::Value = serde_json::from_slice(&plugins.stdout)?;
            ensure!(
                plugins_json
                    .as_array()
                    .is_some_and(|arr| arr.iter().any(|p| p["id"] == "agena.fs")),
                "plugins output missing agena.fs: {plugins_json}"
            );

            let help = run_cli(&[
                "tool",
                "--session",
                &session_id,
                "help",
                "fs.stat",
                "--json",
            ])
            .await?;
            ensure!(
                help.status.success(),
                "tool help failed: {}",
                String::from_utf8_lossy(&help.stderr)
            );
            let help_json: serde_json::Value = serde_json::from_slice(&help.stdout)?;
            assert_eq!(help_json[0]["canonical_name"], "agena.fs.stat");

            let call_out = run_cli(&[
                "tool",
                "--session",
                &session_id,
                "call",
                "fs.stat",
                r#"{"path":"cli_target.txt"}"#,
            ])
            .await?;
            ensure!(
                call_out.status.success(),
                "session tool call failed: {}",
                String::from_utf8_lossy(&call_out.stderr)
            );
            let stat_json: serde_json::Value = serde_json::from_slice(&call_out.stdout)?;
            assert_eq!(stat_json["size"], "standalone cli marker\n".len());

            // Shorthand native-CLI flag invocation + per-tool `--help` in session mode.
            let direct_help =
                run_cli(&["tool", "--session", &session_id, "fs.stat", "--help"]).await?;
            ensure!(
                direct_help.status.success(),
                "direct tool --help failed: {}",
                String::from_utf8_lossy(&direct_help.stderr)
            );
            let direct_help_text = String::from_utf8_lossy(&direct_help.stdout);
            ensure!(
                direct_help_text.contains("Usage: agena tool fs.stat --path <string>"),
                "expected Usage line in standalone direct --help: {direct_help_text}"
            );

            let direct_out = run_cli(&[
                "tool",
                "--session",
                &session_id,
                "fs.stat",
                "--path",
                "cli_target.txt",
            ])
            .await?;
            ensure!(
                direct_out.status.success(),
                "direct session tool call failed: {}",
                String::from_utf8_lossy(&direct_out.stderr)
            );
            let direct_stat: serde_json::Value = serde_json::from_slice(&direct_out.stdout)?;
            assert_eq!(direct_stat["size"], "standalone cli marker\n".len());

            // Workspace/operator mode (without --session) with native CLI flags.
            let ws_str = workspace.to_string_lossy().into_owned();
            let op_out = run_cli(&[
                "tool",
                "--workspace",
                &ws_str,
                "fs.stat",
                "--path",
                "cli_target.txt",
            ])
            .await?;
            ensure!(
                op_out.status.success(),
                "workspace tool call failed: {}",
                String::from_utf8_lossy(&op_out.stderr)
            );
            let op_json: serde_json::Value = serde_json::from_slice(&op_out.stdout)?;
            assert_eq!(op_json["size"], "standalone cli marker\n".len());

            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn shell_bridge_forwards_nested_tool_attachments_to_the_parent_result() -> TestResult {
    fixture_without_memory()
        .model_options(agena_testkit::ModelOptions {
            default_timeout: Duration::from_secs(30),
            max_record_bytes: 1024 * 1024,
            ..Default::default()
        })
        .configure_global(|config| {
            config["sandbox"] = json!(false);
            config["providers"]["testkit"]["adapters"]["openai_responses"]["models"]["fake-model"]
                ["input"] = json!(["text", "image", "file"]);
        })
        .expect_plugin("agena.shell")
        .seed_file("workspace/source.txt", b"media bridge marker\n".to_vec())
        .seed_file(
            "workspace/pixel.png",
            base64::engine::general_purpose::STANDARD
                .decode("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=")
                .unwrap(),
        )
        .run(|case| async move {
            let user = user(&case).await?;
            let result = call(
                &user,
                "shell.exec",
                json!({
                    "command": r#"
set -e
agena tool fs.read --file-path source.txt --mode attachment --envelope >/dev/null
agena tool fs.read_media --path pixel.png --envelope >/dev/null
printf 'BRIDGED=ok'
"#
                }),
            )
            .await?;
            let data = result.data()?;
            ensure!(
                data["exit_code"] == 0,
                "shell bridge media probe failed: {data}"
            );
            let attachments = result.attachments()?;
            ensure!(
                attachments.len() == 2,
                "expected both nested tool attachments in the parent shell result: {attachments:?}"
            );
            ensure!(
                attachments.iter().any(|item| item.mime == "text/plain"),
                "missing fs.read attachment: {attachments:?}"
            );
            ensure!(
                attachments.iter().any(|item| item.mime == "image/png"),
                "missing fs.read_media attachment: {attachments:?}"
            );
            let requests = case.model().requests();
            let followup = requests
                .last()
                .context("missing follow-up model request")?;
            ensure!(
                !followup.body_truncated,
                "follow-up request body was truncated before attachment inspection"
            );
            let body = followup.body.to_string();
            ensure!(
                body.contains(r#""type":"input_image""#)
                    && body.contains("data:image/png;base64"),
                "model follow-up request did not contain the bridged image attachment: {body}"
            );
            ensure!(
                body.contains("media bridge marker"),
                "model follow-up request did not contain the bridged text-file attachment: {body}"
            );
            Ok(())
        })
        .await
}
