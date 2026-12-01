//! Real thin-CLI (`exec`, `review`, `debug session`) settlement and
//! complete-output regression scenarios against an isolated product server.

use std::{process::Stdio, time::Duration};

use agena_testkit::{Reply, RequestMatch, TestResult};
use anyhow::{Context, ensure};
use serde_json::Value;
use tokio::process::Command;

use super::fixture;

const CLI_PASSWORD: &str = "cli-settlement-test-password";
const LARGE_MINIMUM_BYTES: usize = 9 * 1024 * 1024;
const CHUNK_BYTES: usize = 16 * 1024;

fn spawn_thin_cli(
    base_url: &str,
    data_dir: &std::path::Path,
    workspace: &std::path::Path,
    args: &[&str],
) -> anyhow::Result<tokio::process::Child> {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_agena"));
    cmd.arg("--server")
        .arg(base_url.trim_end_matches('/'))
        .arg("--server-password")
        .arg(CLI_PASSWORD)
        .arg("--data-dir")
        .arg(data_dir)
        .args(args)
        .current_dir(workspace)
        .env("AGENA_RUNTIME_BOOTSTRAP_FORBIDDEN", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    cmd.spawn().context("spawn thin Agena CLI")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_exec_and_review_wait_for_delayed_completion_and_preserve_exact_bytes() -> TestResult {
    fixture()
        .password(CLI_PASSWORD)
        .case_timeout(Duration::from_secs(120))
        .run(|case| async move {
            let base_url = case.http().await.base_url().to_owned();
            let data_dir = case.paths().data_dir.clone();
            let workspace = case.workspace().to_path_buf();
            let ws_str = workspace.to_string_lossy().into_owned();

            let cases = [
                (
                    "exec-text",
                    vec![
                        "exec",
                        "--workspace",
                        ws_str.as_str(),
                        "Return delayed exec text fixture.",
                    ],
                    false,
                    "CLI_PARTIAL_FIRST_DELTA\n",
                    "  CLI_EXEC 你好 🦀\tfirst  \r\nsecond\nend  ",
                ),
                (
                    "review-text",
                    vec![
                        "review",
                        "--workspace",
                        ws_str.as_str(),
                        "--base",
                        "cli-fixture-base",
                    ],
                    false,
                    "CLI_PARTIAL_FIRST_DELTA\n",
                    "  CLI_REVIEW 检查 🦀\tline  \nend  \n",
                ),
                (
                    "review-json",
                    vec![
                        "review",
                        "--workspace",
                        ws_str.as_str(),
                        "--json",
                        "--base",
                        "cli-fixture-base",
                    ],
                    true,
                    "CLI_PARTIAL_FIRST_DELTA\n",
                    "CLI_REVIEW_JSON\r\n正文  🦀\tend  ",
                ),
            ];

            for (label, args, as_json, first_delta, rest) in cases {
                let expected = format!("{first_delta}{rest}");
                let step = case
                    .model()
                    .expect(RequestMatch::any())
                    .reply(Reply::text_chunks([first_delta, rest]).hold_after_chunks(1));

                let mut child = spawn_thin_cli(&base_url, &data_dir, &workspace, &args)?;
                step.observed().await?;
                // Keep the provider held after the first delta; an acceptance-only
                // or partial-reply CLI would exit prematurely here.
                tokio::time::sleep(Duration::from_millis(350)).await;
                ensure!(
                    child.try_wait()?.is_none(),
                    "{label}: CLI exited before the delayed model reply completed"
                );
                step.release();
                let output =
                    tokio::time::timeout(Duration::from_secs(30), child.wait_with_output())
                        .await
                        .with_context(|| format!("{label}: CLI timed out"))??;
                ensure!(
                    output.status.success(),
                    "{label}: CLI failed ({}): {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr)
                );
                step.finished().await?;

                let raw = String::from_utf8(output.stdout)?;
                ensure!(
                    !raw.contains("[Content projection truncated]"),
                    "{label}: full CLI output used a bounded projection"
                );
                let actual = if as_json {
                    let decoded: Value = serde_json::from_str(&raw)?;
                    decoded["text"]
                        .as_str()
                        .context("exec/review --json missing text")?
                        .to_owned()
                } else {
                    raw.strip_suffix('\n').unwrap_or(&raw).to_owned()
                };
                ensure!(
                    actual == expected,
                    "{label}: CLI body mismatch\nexpected: {expected:?}\nactual:   {actual:?}"
                );
            }
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_exec_and_debug_session_preserve_complete_large_output() -> TestResult {
    fixture()
        .password(CLI_PASSWORD)
        .case_timeout(Duration::from_secs(180))
        .model_options(agena_testkit::ModelOptions {
            max_response_bytes: 32 * 1024 * 1024,
            default_timeout: Duration::from_secs(60),
            ..Default::default()
        })
        .run(|case| async move {
            let base_url = case.http().await.base_url().to_owned();
            let data_dir = case.paths().data_dir.clone();
            let workspace = case.workspace().to_path_buf();
            let ws_str = workspace.to_string_lossy().into_owned();

            let prefix = "CLI_PARTIAL_FIRST_DELTA\n";
            let unit = "正文 🦀 中文\ttrailing spaces  \r\nnext line\n";
            let repeats = LARGE_MINIMUM_BYTES / unit.len() + 1;
            let mut body = String::with_capacity(LARGE_MINIMUM_BYTES + 128);
            body.push_str("CLI_LARGE_BEGIN\n");
            for _ in 0..repeats {
                body.push_str(unit);
            }
            body.push_str("CLI_LARGE_END  \n");
            ensure!(
                body.len() > 8 * 1024 * 1024,
                "large fixture must exceed the 8 MiB preview ceiling"
            );
            let expected = format!("{prefix}{body}");

            let mut chunks = Vec::new();
            chunks.push(prefix.to_owned());
            let mut start = 0;
            while start < body.len() {
                let mut end = (start + CHUNK_BYTES).min(body.len());
                while end < body.len() && !body.is_char_boundary(end) {
                    end += 1;
                }
                chunks.push(body[start..end].to_owned());
                start = end;
            }

            let step = case
                .model()
                .expect(RequestMatch::user_text("Return large output fixture."))
                .reply(Reply::text_chunks(chunks).hold_after_chunks(1));

            let mut child = spawn_thin_cli(
                &base_url,
                &data_dir,
                &workspace,
                &[
                    "exec",
                    "--workspace",
                    &ws_str,
                    "--json",
                    "Return large output fixture.",
                ],
            )?;
            step.observed().await?;
            tokio::time::sleep(Duration::from_millis(350)).await;
            ensure!(
                child.try_wait()?.is_none(),
                "exec --json exited before large reply completed"
            );
            step.release();
            let output = tokio::time::timeout(Duration::from_secs(90), child.wait_with_output())
                .await
                .context("large exec --json timed out")??;
            ensure!(
                output.status.success(),
                "large exec --json failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
            step.finished().await?;

            let decoded: Value = serde_json::from_slice(&output.stdout)?;
            let session_id = decoded["session"]["id"]
                .as_i64()
                .context("exec --json missing session.id")?;
            let actual_exec = decoded["text"]
                .as_str()
                .context("exec --json missing text")?;
            ensure!(
                actual_exec == expected,
                "exec --json large body mismatch (expected {}B, got {}B)",
                expected.len(),
                actual_exec.len()
            );

            let sid = session_id.to_string();
            for as_json in [true, false] {
                let args: Vec<&str> = if as_json {
                    vec!["debug", "session", &sid, "--json"]
                } else {
                    vec!["debug", "session", &sid]
                };
                let dbg = spawn_thin_cli(&base_url, &data_dir, &workspace, &args)?;
                let dbg_out = tokio::time::timeout(Duration::from_secs(60), dbg.wait_with_output())
                    .await
                    .context("debug session timed out")??;
                ensure!(
                    dbg_out.status.success(),
                    "debug session (json={as_json}) failed: {}",
                    String::from_utf8_lossy(&dbg_out.stderr)
                );
                let raw = String::from_utf8(dbg_out.stdout)?;
                ensure!(
                    !raw.contains("[Content projection truncated]"),
                    "debug session (json={as_json}) truncated large output"
                );
                let actual = if as_json {
                    let parsed: Value = serde_json::from_str(&raw)?;
                    ensure!(parsed["session"]["id"] == session_id);
                    let replies: Vec<&Value> = parsed["runs"]
                        .as_array()
                        .context("debug session missing runs")?
                        .iter()
                        .filter(|run| run["role"] == "assistant")
                        .collect();
                    ensure!(replies.len() == 1, "expected exactly one assistant run");
                    replies[0]["text"]
                        .as_str()
                        .context("debug run missing text")?
                        .to_owned()
                } else {
                    let marker = "\n\n[assistant #";
                    let (_, after_marker) = raw
                        .split_once(marker)
                        .context("debug text output missing assistant header")?;
                    let (_, text) = after_marker
                        .split_once("]\n")
                        .context("debug text output missing header newline")?;
                    text.strip_suffix('\n').unwrap_or(text).to_owned()
                };
                ensure!(
                    actual == expected,
                    "debug session (json={as_json}) large body mismatch (expected {}B, got {}B)",
                    expected.len(),
                    actual.len()
                );
            }
            Ok(())
        })
        .await
}
