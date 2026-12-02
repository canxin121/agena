use std::io;
use std::path::Path;
use std::process::Stdio;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use agena_domain::text::Utf8StreamDecoder;
use agena_process::bounded_io::{StreamCapture, read_stream_head};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use dashmap::DashMap;
use tokio::io::{AsyncRead, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::Mutex;

const DEFAULT_GIT_TIMEOUT: Duration = Duration::from_secs(60);
pub(crate) const MAX_GIT_STREAM_BYTES: usize = 16 * 1024 * 1024;

#[derive(Debug)]
pub(crate) struct GitCommandCapture {
    pub code: i32,
    pub stdout: String,
    pub stderr: String,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
    pub stdout_observed_bytes: usize,
    pub stderr_observed_bytes: usize,
}

impl GitCommandCapture {
    fn from_streams(code: i32, stdout: StreamCapture, stderr: StreamCapture) -> Self {
        Self {
            code,
            stdout_truncated: stdout.truncated,
            stderr_truncated: stderr.truncated,
            stdout_observed_bytes: stdout.observed_bytes,
            stderr_observed_bytes: stderr.observed_bytes,
            stdout: git_stream_text(stdout),
            stderr: git_stream_text(stderr),
        }
    }

    fn into_parts(self) -> (i32, String, String) {
        (self.code, self.stdout, self.stderr)
    }
}

async fn read_git_stream<R: AsyncRead + Unpin>(reader: Option<R>) -> io::Result<StreamCapture> {
    match reader {
        Some(reader) => read_stream_head(reader, MAX_GIT_STREAM_BYTES).await,
        None => Ok(StreamCapture {
            bytes: Vec::new(),
            observed_bytes: 0,
            truncated: false,
        }),
    }
}

async fn join_git_streams(
    mut stdout_task: tokio::task::JoinHandle<io::Result<StreamCapture>>,
    mut stderr_task: tokio::task::JoinHandle<io::Result<StreamCapture>>,
) -> Result<(StreamCapture, StreamCapture), String> {
    let stdout_abort = stdout_task.abort_handle();
    let stderr_abort = stderr_task.abort_handle();
    match tokio::time::timeout(Duration::from_secs(2), async {
        tokio::join!(&mut stdout_task, &mut stderr_task)
    })
    .await
    {
        Ok((stdout, stderr)) => {
            let stdout = stdout
                .map_err(|error| {
                    agena_failure::diagnostic::format_error_chain_with_context(
                        "git stdout reader task failed",
                        &error,
                    )
                })?
                .map_err(|error| {
                    agena_failure::diagnostic::format_error_chain_with_context(
                        "failed to read git stdout",
                        &error,
                    )
                })?;
            let stderr = stderr
                .map_err(|error| {
                    agena_failure::diagnostic::format_error_chain_with_context(
                        "git stderr reader task failed",
                        &error,
                    )
                })?
                .map_err(|error| {
                    agena_failure::diagnostic::format_error_chain_with_context(
                        "failed to read git stderr",
                        &error,
                    )
                })?;
            Ok((stdout, stderr))
        }
        Err(timeout_error) => {
            stdout_abort.abort();
            stderr_abort.abort();
            let (stdout_join, stderr_join) = tokio::join!(stdout_task, stderr_task);
            let mut diagnostic = agena_failure::diagnostic::format_error_chain_with_context(
                "timed out after 2 seconds while draining git stdout and stderr",
                &timeout_error,
            );
            for (stream, result) in [("stdout", stdout_join), ("stderr", stderr_join)] {
                if let Err(error) = result
                    && !error.is_cancelled()
                {
                    diagnostic.push_str("; additionally, ");
                    diagnostic.push_str(
                        &agena_failure::diagnostic::format_error_chain_with_context(
                            format!("git {stream} reader did not stop cleanly after abort"),
                            &error,
                        ),
                    );
                }
            }
            Err(diagnostic)
        }
    }
}

fn git_stream_text(capture: StreamCapture) -> String {
    String::from_utf8(capture.bytes).unwrap_or_else(|error| {
        if capture.truncated {
            Utf8StreamDecoder::new().push(error.as_bytes())
        } else {
            String::from_utf8_lossy(error.as_bytes()).into_owned()
        }
    })
}

fn parse_git_subcommand<'a>(args: &'a [&'a str]) -> Option<&'a str> {
    let mut i = 0usize;
    while i < args.len() {
        let token = args[i].trim();
        if token.is_empty() {
            i += 1;
            continue;
        }
        // Skip common global options before the subcommand.
        if token == "-c"
            || token == "-C"
            || token == "--git-dir"
            || token == "--work-tree"
            || token == "--namespace"
            || token == "--super-prefix"
            || token == "--config-env"
        {
            i += 2;
            continue;
        }
        if token.starts_with('-') {
            i += 1;
            continue;
        }
        return Some(token);
    }
    None
}

fn operation_from_args(args: &[&str]) -> Option<&'static str> {
    let subcommand = parse_git_subcommand(args)?;
    match subcommand {
        "commit" => Some("commit"),
        "push" => Some("push"),
        "pull" => Some("pull"),
        "fetch" => Some("fetch"),
        "rebase" => Some("rebase"),
        "merge" => Some("merge"),
        "cherry-pick" => Some("cherry-pick"),
        "revert" => Some("revert"),
        "add" => Some("stage"),
        "apply" => {
            let reverse = args.contains(&"--reverse");
            let cached = args.contains(&"--cached");
            if reverse && cached {
                Some("unstage")
            } else if reverse {
                Some("discard")
            } else if cached {
                Some("stage")
            } else {
                Some("patch")
            }
        }
        _ => None,
    }
}

fn emit_git_diagnostics(args: &[&str], code: i32, stdout: &str, stderr: &str, elapsed: Duration) {
    let Some(operation) = operation_from_args(args) else {
        return;
    };

    let latency_ms = elapsed.as_secs_f64() * 1000.0;
    if code == 0 {
        tracing::info!(
            target: "agena.git.metrics",
            git_operation = operation,
            git_success = true,
            git_exit_code = code,
            git_latency_ms = latency_ms,
            "git operation finished"
        );
        return;
    }

    let classification = super::utils::classify_git_failure(code, stdout, stderr);
    let error_code = classification.map(|it| it.code).unwrap_or("git_failed");
    let error_category = classification.map(|it| it.category).unwrap_or("unknown");
    let retryable = classification.map(|it| it.retryable).unwrap_or(false);

    tracing::warn!(
        target: "agena.git.metrics",
        git_operation = operation,
        git_success = false,
        git_exit_code = code,
        git_latency_ms = latency_ms,
        git_error_code = error_code,
        git_error_category = error_category,
        git_retryable = retryable,
        "git operation failed"
    );
}

fn git_timeout() -> Duration {
    if let Ok(v) = std::env::var("AGENA_GIT_TIMEOUT_MS")
        && let Ok(ms) = v.trim().parse::<u64>()
        && ms > 0
    {
        return Duration::from_millis(ms);
    }
    DEFAULT_GIT_TIMEOUT
}

// VS Code queues git operations per repository. Do the same server-side so we don't
// race on the index/worktree (and to reduce index.lock errors under rapid UI clicks).
static REPO_LOCKS: OnceLock<DashMap<String, Arc<Mutex<()>>>> = OnceLock::new();

pub(crate) type RepoLockGuard = tokio::sync::OwnedMutexGuard<()>;

fn repo_lock_key(dir: &Path) -> String {
    dir.to_string_lossy().to_string()
}

pub(crate) async fn lock_repo(dir: &Path) -> Result<RepoLockGuard, Response> {
    let key = repo_lock_key(dir);
    let locks = REPO_LOCKS.get_or_init(DashMap::new);
    let m = if let Some(v) = locks.get(&key) {
        v.value().clone()
    } else {
        let v = Arc::new(Mutex::new(()));
        locks.insert(key.clone(), v.clone());
        v
    };

    match tokio::time::timeout(Duration::from_secs(10), m.clone().lock_owned()).await {
        Ok(g) => Ok(g),
        Err(error) => {
            tracing::warn!(
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "timed out after 10s while waiting for the repository operation lock",
                    &error,
                ),
                "repository operation lock acquisition timed out"
            );
            Err((
                StatusCode::CONFLICT,
                Json(serde_json::json!({
                    "error": "Repository is busy running another git operation",
                    "code": "git_busy",
                    "hint": "Wait for the current operation to finish, then retry.",
                })),
            )
                .into_response())
        }
    }
}

pub(crate) fn git_success_response() -> Response {
    Json(serde_json::json!({"success": true})).into_response()
}

fn git_command_error_response_with_status(
    status: StatusCode,
    error: &str,
    code: Option<&str>,
) -> Response {
    match code {
        Some(code) => (
            status,
            Json(serde_json::json!({"error": error.trim(), "code": code})),
        )
            .into_response(),
        None => (status, Json(serde_json::json!({"error": error.trim()}))).into_response(),
    }
}

pub(crate) fn git_command_transport_error_response(
    context: &str,
    error: &str,
    code: Option<&str>,
) -> Response {
    let diagnostic = if context.trim().is_empty() || error.starts_with(context) {
        error.to_owned()
    } else {
        format!("{context}: {error}")
    };
    tracing::error!(
        operation = context,
        diagnostic = %diagnostic,
        "Git command transport failed before an exit status was available"
    );
    let public = agena_failure::diagnostic::user_message_with_context(&diagnostic, 400);
    let public = if public.is_empty() {
        "Git command could not be executed".to_owned()
    } else {
        public
    };
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(serde_json::json!({
            "error": public,
            "code": code.unwrap_or("git_process_failed"),
        })),
    )
        .into_response()
}

pub(crate) fn git_command_result_or_log(
    result: Result<(i32, String, String), String>,
    context: &str,
) -> Option<(i32, String, String)> {
    match result {
        Ok(result) => Some(result),
        Err(error) => {
            tracing::error!(
                operation = context,
                diagnostic = %error,
                "best-effort Git command transport failed"
            );
            None
        }
    }
}

pub(crate) async fn run_git_checked_with_status(
    directory: &Path,
    args: &[&str],
    failure_status: StatusCode,
    failure_code: Option<&str>,
) -> Result<(String, String), Response> {
    run_git_capture_checked(directory, args, failure_status, failure_code)
        .await
        .map(|capture| (capture.stdout, capture.stderr))
}

pub(crate) async fn run_git_capture_checked(
    directory: &Path,
    args: &[&str],
    failure_status: StatusCode,
    failure_code: Option<&str>,
) -> Result<GitCommandCapture, Response> {
    let capture = match run_git_capture(directory, args).await {
        Ok(result) => result,
        Err(error) => {
            return Err(git_command_transport_error_response(
                "execute checked Git command",
                &error,
                failure_code,
            ));
        }
    };
    if capture.code == 0 {
        return Ok(capture);
    }
    if let Some(resp) = super::map_git_failure(capture.code, &capture.stdout, &capture.stderr) {
        return Err(resp);
    }
    Err(git_command_error_response_with_status(
        failure_status,
        &capture.stderr,
        failure_code,
    ))
}

pub(crate) async fn run_git_checked(
    directory: &Path,
    args: &[&str],
    failure_code: Option<&str>,
) -> Result<(String, String), Response> {
    run_git_checked_with_status(
        directory,
        args,
        StatusCode::INTERNAL_SERVER_ERROR,
        failure_code,
    )
    .await
}

pub(crate) async fn run_git_env_checked_with_status(
    directory: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
    failure_status: StatusCode,
    failure_code: Option<&str>,
) -> Result<(String, String), Response> {
    let (code, out, err) = match run_git_env(directory, args, extra_env).await {
        Ok(result) => result,
        Err(error) => {
            return Err(git_command_transport_error_response(
                "execute checked Git command with environment",
                &error,
                failure_code,
            ));
        }
    };
    if code == 0 {
        return Ok((out, err));
    }
    if let Some(resp) = super::map_git_failure(code, &out, &err) {
        return Err(resp);
    }
    Err(git_command_error_response_with_status(
        failure_status,
        &err,
        failure_code,
    ))
}

pub(crate) async fn run_git_env_checked(
    directory: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
    failure_code: Option<&str>,
) -> Result<(String, String), Response> {
    run_git_env_checked_with_status(
        directory,
        args,
        extra_env,
        StatusCode::INTERNAL_SERVER_ERROR,
        failure_code,
    )
    .await
}

pub(crate) async fn run_locked_git_checked(
    q: &super::DirectoryQuery,
    args: &[&str],
    failure_code: Option<&str>,
) -> Result<(String, String), Response> {
    let (dir, _guard) = super::require_locked_directory(q).await?;
    run_git_checked(&dir, args, failure_code).await
}

pub(crate) async fn run_locked_git_checked_with_status(
    q: &super::DirectoryQuery,
    args: &[&str],
    failure_status: StatusCode,
    failure_code: Option<&str>,
) -> Result<(String, String), Response> {
    let (dir, _guard) = super::require_locked_directory(q).await?;
    run_git_checked_with_status(&dir, args, failure_status, failure_code).await
}

pub(crate) async fn run_locked_git_env_checked(
    q: &super::DirectoryQuery,
    args: &[&str],
    extra_env: &[(&str, &str)],
    failure_code: Option<&str>,
) -> Result<(String, String), Response> {
    let (dir, _guard) = super::require_locked_directory(q).await?;
    run_git_env_checked(&dir, args, extra_env, failure_code).await
}

pub(crate) async fn run_locked_git_env_checked_with_status(
    q: &super::DirectoryQuery,
    args: &[&str],
    extra_env: &[(&str, &str)],
    failure_status: StatusCode,
    failure_code: Option<&str>,
) -> Result<(String, String), Response> {
    let (dir, _guard) = super::require_locked_directory(q).await?;
    run_git_env_checked_with_status(&dir, args, extra_env, failure_status, failure_code).await
}

pub(crate) async fn run_git_env(
    directory: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
) -> Result<(i32, String, String), String> {
    run_git_command(directory, args, extra_env, None)
        .await
        .map(GitCommandCapture::into_parts)
}

async fn run_git_command(
    directory: &Path,
    args: &[&str],
    extra_env: &[(&str, &str)],
    input: Option<&str>,
) -> Result<GitCommandCapture, String> {
    let started_at = Instant::now();

    let mut cmd = Command::new("git");
    cmd.args(args)
        .current_dir(directory)
        // Prevent hanging on interactive credential prompts.
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GCM_INTERACTIVE", "Never")
        // Prevent spawning an interactive editor in server mode.
        .env("GIT_EDITOR", "true")
        .env("EDITOR", "true")
        // Ensure that non-interactive git operations never steal the server's TTY
        // (e.g. pinentry-tty printing a passphrase prompt in the server console).
        .env("GPG_TTY", "")
        .stdin(if input.is_some() { Stdio::piped() } else { Stdio::null() })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    for (k, v) in extra_env {
        cmd.env(k, v);
    }

    let mut child = agena_process::spawn(cmd).map_err(|error| {
        agena_failure::diagnostic::format_error_chain_with_context(
            if input.is_some() {
                "failed to spawn the git process with stdin"
            } else {
                "failed to spawn the git process"
            },
            &error,
        )
    })?;

    // Drain both output pipes while stdin is written. Writing first can
    // deadlock when git emits enough diagnostics to fill stdout/stderr before
    // it has consumed the complete patch from stdin.
    let stdin_task = input.zip(child.stdin().take()).map(|(input, mut stdin)| {
        let input = input.as_bytes().to_vec();
        tokio::spawn(async move {
            stdin.write_all(&input).await?;
            stdin.shutdown().await
        })
    });
    let stdout_task = tokio::spawn(read_git_stream(child.stdout().take()));
    let stderr_task = tokio::spawn(read_git_stream(child.stderr().take()));

    let timeout = git_timeout();
    let mut timed_out = false;
    let status = tokio::select! {
        status = child.wait() => status,
        _ = tokio::time::sleep(timeout) => {
            timed_out = true;
            child.terminate(Duration::from_millis(150)).await
        }
    };

    let status_result = status.map_err(|error| {
        agena_failure::diagnostic::format_error_chain_with_context(
            if timed_out {
                "failed to terminate and wait for the timed-out git process"
            } else {
                "failed to wait for the git process"
            },
            &error,
        )
    });

    let stdin_result = if let Some(mut stdin_task) = stdin_task {
        let stdin_abort = stdin_task.abort_handle();
        match tokio::time::timeout(Duration::from_secs(2), &mut stdin_task).await {
            Ok(result) => match result {
                Ok(result) => result.map_err(|error| {
                    agena_failure::diagnostic::format_error_chain_with_context(
                        "failed to write or close git stdin",
                        &error,
                    )
                }),
                Err(error) => Err(agena_failure::diagnostic::format_error_chain_with_context(
                    "git stdin writer task failed",
                    &error,
                )),
            },
            Err(timeout_error) => {
                stdin_abort.abort();
                let join_result = stdin_task.await;
                let mut diagnostic = agena_failure::diagnostic::format_error_chain_with_context(
                    "timed out after 2 seconds while finishing git stdin",
                    &timeout_error,
                );
                if let Err(error) = join_result
                    && !error.is_cancelled()
                {
                    diagnostic.push_str("; additionally, ");
                    diagnostic.push_str(
                        &agena_failure::diagnostic::format_error_chain_with_context(
                            "git stdin writer did not stop cleanly after abort",
                            &error,
                        ),
                    );
                }
                Err(diagnostic)
            }
        }
    } else {
        Ok(())
    };

    let streams_result = join_git_streams(stdout_task, stderr_task).await;
    let mut failures = Vec::new();
    let status = match status_result {
        Ok(status) => Some(status),
        Err(error) => {
            failures.push(error);
            None
        }
    };
    if let Err(error) = stdin_result {
        failures.push(error);
    }
    let streams = match streams_result {
        Ok(streams) => Some(streams),
        Err(error) => {
            failures.push(error);
            None
        }
    };
    if !failures.is_empty() {
        return Err(failures.join("; additionally, "));
    }
    let status = status.expect("git process status is present when no failure was recorded");
    let (stdout, stderr) =
        streams.expect("git stream output is present when no failure was recorded");
    // Use a conventional timeout exit code so callers can classify.
    let code = if timed_out {
        124
    } else {
        status.code().unwrap_or(1)
    };
    let mut capture = GitCommandCapture::from_streams(code, stdout, stderr);
    if timed_out {
        let prefix = format!("git command timed out after {}ms\n", timeout.as_millis());
        if capture.stderr.trim().is_empty() {
            capture.stderr = prefix;
        } else {
            capture.stderr.insert_str(0, &prefix);
        }
    }
    if capture.stdout_truncated || capture.stderr_truncated {
        tracing::debug!(
            stdout_truncated = capture.stdout_truncated,
            stderr_truncated = capture.stderr_truncated,
            stdout_observed_bytes = capture.stdout_observed_bytes,
            stderr_observed_bytes = capture.stderr_observed_bytes,
            "Git command output exceeded its capture limit"
        );
    }
    emit_git_diagnostics(
        args,
        code,
        &capture.stdout,
        &capture.stderr,
        started_at.elapsed(),
    );
    Ok(capture)
}

pub(crate) async fn run_git_capture(
    directory: &Path,
    args: &[&str],
) -> Result<GitCommandCapture, String> {
    run_git_command(directory, args, &[], None).await
}

pub(crate) async fn run_git_with_input(
    directory: &Path,
    args: &[&str],
    input: &str,
) -> Result<(i32, String, String), String> {
    run_git_command(directory, args, &[], Some(input))
        .await
        .map(GitCommandCapture::into_parts)
}

pub(crate) async fn run_git(
    directory: &Path,
    args: &[&str],
) -> Result<(i32, String, String), String> {
    run_git_capture(directory, args)
        .await
        .map(GitCommandCapture::into_parts)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncReadExt as _;

    #[tokio::test]
    async fn capture_drains_through_the_limit_without_marking_or_splitting_text() {
        let stdout = tokio::io::repeat(b'x')
            .take((MAX_GIT_STREAM_BYTES - 1) as u64)
            .chain("🙂\n".as_bytes());
        let stderr = tokio::io::repeat(b'y').take(MAX_GIT_STREAM_BYTES as u64);
        let (stdout, stderr) =
            tokio::join!(read_git_stream(Some(stdout)), read_git_stream(Some(stderr)),);
        let capture = GitCommandCapture::from_streams(0, stdout.unwrap(), stderr.unwrap());

        assert!(capture.stdout_truncated);
        assert_eq!(capture.stdout_observed_bytes, MAX_GIT_STREAM_BYTES + 4);
        assert_eq!(capture.stdout.len(), MAX_GIT_STREAM_BYTES - 1);
        assert!(capture.stdout.bytes().all(|byte| byte == b'x'));
        assert!(!capture.stderr_truncated);
        assert_eq!(capture.stderr_observed_bytes, MAX_GIT_STREAM_BYTES);
        assert_eq!(capture.stderr.len(), MAX_GIT_STREAM_BYTES);
    }
}
