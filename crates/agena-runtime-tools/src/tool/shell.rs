//! Tokio-native foreground shell executor.
//!
//! Process lifecycle, pipe draining, timeout, and cancellation all run on the
//! Tokio runtime. Filesystem and tool permissions remain runtime-owned; this
//! opt-in OS sandbox wrapping is applied before this runner by shell_sandbox.

use std::collections::HashMap;
use std::io;
use std::pin::Pin;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, LazyLock};
use std::task::{Context, Poll, ready};
use std::time::{Duration, Instant};

use agena_domain::text::Utf8StreamDecoder;
use agena_process::ManagedChild;
use agena_process::bounded_io::read_stream_head_tail;
use agena_tool::{ShellError, ShellOutput, ShellRequest};
use tokio::io::{AsyncRead, ReadBuf};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

use super::ToolError;

const MAX_CAPTURE_BYTES_PER_STREAM: usize = 1024 * 1024;
const MAX_CONCURRENT_SHELL_WORKERS: usize = 16;

pub(crate) struct ForegroundShellOutput {
    pub(crate) output: ShellOutput,
    stdout: CaptureStats,
    stderr: CaptureStats,
}

#[derive(Default)]
struct CaptureStats {
    observed_bytes: usize,
    truncated: bool,
}

#[derive(Default)]
struct CapturedStream {
    text: String,
    stats: CaptureStats,
}

impl ForegroundShellOutput {
    pub(crate) fn preview(&self, text: &str, max_output_bytes: Option<u32>) -> (String, bool) {
        let observed_bytes = (self.stdout.truncated || self.stderr.truncated).then(|| {
            self.stdout
                .observed_bytes
                .saturating_add(self.stderr.observed_bytes)
        });
        agena_tool::shell::truncate_shell_output_with_observed_bytes(
            text,
            crate::process_output::text_budget(max_output_bytes, false),
            observed_bytes,
        )
    }

    pub(crate) fn record_capture_metadata(&self, view: &mut super::ToolExecutionView) {
        for (stream, stats) in [("stdout", &self.stdout), ("stderr", &self.stderr)] {
            view.metadata.insert(
                format!("{stream}_observed_bytes"),
                stats.observed_bytes.to_string(),
            );
            view.metadata.insert(
                format!("{stream}_capture_truncated"),
                stats.truncated.to_string(),
            );
        }
    }
}

static SHELL_WORKERS: LazyLock<Arc<tokio::sync::Semaphore>> =
    LazyLock::new(|| Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_SHELL_WORKERS)));

pub(crate) async fn acquire_worker_permit() -> Result<tokio::sync::OwnedSemaphorePermit, ToolError>
{
    Arc::clone(&SHELL_WORKERS)
        .acquire_owned()
        .await
        .map_err(|error| {
            ToolError::plugin(agena_failure::diagnostic::format_error_chain_with_context(
                "acquire a shell worker permit",
                &error,
            ))
        })
}

/// Run a foreground command and, when `live` is attached, report every chunk it
/// produces while it is still running. Capture facts travel with the result.
pub(crate) async fn execute_with_sink(
    request: &ShellRequest,
    cancellation: Option<&CancellationToken>,
    live: Option<crate::tool::ToolOutputStreams>,
) -> Result<ForegroundShellOutput, ShellError> {
    validate(request).await?;

    let env = sanitize_env(&request.env);
    let (program, args) = request
        .command
        .split_first()
        .ok_or_else(|| ShellError::InvalidRequest("command must not be empty".to_string()))?;

    let mut command = Command::new(program);
    command
        .args(args)
        .current_dir(&request.cwd)
        .env_clear()
        .envs(env.iter())
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    let started = Instant::now();
    let mut child = agena_process::spawn(command).map_err(ShellError::Spawn)?;
    let stdout_handle = child.stdout().take().map(|reader| {
        spawn_drain_channel(
            reader,
            live.clone(),
            agena_domain::CommandOutputStream::Stdout,
        )
    });
    let stderr_handle = child.stderr().take().map(|reader| {
        spawn_drain_channel(
            reader,
            live.clone(),
            agena_domain::CommandOutputStream::Stderr,
        )
    });
    struct DrainGuard(Vec<tokio::task::AbortHandle>);
    impl Drop for DrainGuard {
        fn drop(&mut self) {
            for reader in &self.0 {
                reader.abort();
            }
        }
    }
    let _drains = DrainGuard(
        stdout_handle
            .iter()
            .chain(stderr_handle.iter())
            .map(tokio::task::JoinHandle::abort_handle)
            .collect(),
    );

    let timeout = async {
        match request.timeout_ms {
            Some(timeout_ms) => {
                let _ = agena_async::permission_wait::timeout(
                    Duration::from_millis(timeout_ms),
                    std::future::pending::<()>(),
                )
                .await;
            }
            None => std::future::pending::<()>().await,
        }
    };
    let cancelled = async {
        match cancellation {
            Some(token) => token.cancelled().await,
            None => std::future::pending::<()>().await,
        }
    };
    tokio::pin!(timeout);
    tokio::pin!(cancelled);

    let wait_outcome = tokio::select! {
        biased;
        _ = &mut cancelled => {
            terminate_process_tree(&mut child).await?;
            WaitOutcome::Cancelled
        }
        _ = &mut timeout => {
            let status = terminate_process_tree(&mut child).await?;
            WaitOutcome::TimedOut(status)
        }
        result = child.wait() => {
            WaitOutcome::Exited(result.map_err(ShellError::Wait)?)
        }
    };

    // The direct command may exit while a detached descendant still owns an
    // inherited pipe. `process-wrap` targets the complete group/job here.
    child.start_kill().map_err(ShellError::Wait)?;
    let (stdout, stderr) = match collect_drains(stdout_handle, stderr_handle).await {
        Ok(output) => output,
        Err(error) => {
            if let Some(output) = &live {
                output.record_loss(
                    agena_domain::ContentKind::Log,
                    0,
                    &format!("pipe capture did not finish: {error}"),
                );
            }
            return Err(error);
        }
    };

    if matches!(wait_outcome, WaitOutcome::Cancelled) {
        return Err(ShellError::Cancelled);
    }

    let duration = started.elapsed();
    let (status, timed_out) = match wait_outcome {
        WaitOutcome::Exited(status) => (status, false),
        WaitOutcome::TimedOut(status) => (status, true),
        WaitOutcome::Cancelled => unreachable!("cancelled outcome returned above"),
    };
    let exit_code = status_to_code(status);
    let CapturedStream {
        text: stdout,
        stats: stdout_stats,
    } = stdout;
    let CapturedStream {
        text: stderr,
        stats: stderr_stats,
    } = stderr;
    let aggregated_output = match (stdout.is_empty(), stderr.is_empty()) {
        (true, true) => String::new(),
        (false, true) => stdout.clone(),
        (true, false) => stderr.clone(),
        (false, false) => format!("{stdout}\n{stderr}"),
    };

    Ok(ForegroundShellOutput {
        output: ShellOutput {
            exit_code,
            stdout,
            stderr,
            aggregated_output,
            duration,
            timed_out,
        },
        stdout: stdout_stats,
        stderr: stderr_stats,
    })
}

async fn validate(request: &ShellRequest) -> Result<(), ShellError> {
    if request.command.is_empty() {
        return Err(ShellError::InvalidRequest(
            "command must contain at least one token".to_string(),
        ));
    }
    if request.command[0].trim().is_empty() {
        return Err(ShellError::InvalidRequest(
            "command executable must not be empty".to_string(),
        ));
    }
    let metadata = tokio::fs::metadata(&request.cwd).await.map_err(|_| {
        ShellError::InvalidRequest(format!(
            "shell cwd does not exist: {}",
            request.cwd.display()
        ))
    })?;
    if !metadata.is_dir() {
        return Err(ShellError::InvalidRequest(format!(
            "shell cwd is not a directory: {}",
            request.cwd.display()
        )));
    }
    Ok(())
}

/// Strip environment variables that can hijack a child shell or loader.
pub(crate) fn sanitize_env(env: &HashMap<String, String>) -> HashMap<String, String> {
    const BLOCKED_EXACT: &[&str] = &[
        "BASH_ENV",
        "ENV",
        "LD_PRELOAD",
        "LD_LIBRARY_PATH",
        "LD_AUDIT",
    ];
    const BLOCKED_PREFIXES: &[&str] = &["DYLD_", "LD_", "BASH_FUNC_"];

    env.iter()
        .filter(|(key, _)| {
            !BLOCKED_EXACT
                .iter()
                .any(|name| key.eq_ignore_ascii_case(name))
                && !BLOCKED_PREFIXES
                    .iter()
                    .any(|prefix| starts_with_ascii_case_insensitive(key, prefix))
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}

fn starts_with_ascii_case_insensitive(value: &str, prefix: &str) -> bool {
    value
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

#[derive(Debug, Clone, Copy)]
enum WaitOutcome {
    Exited(ExitStatus),
    TimedOut(ExitStatus),
    Cancelled,
}

async fn terminate_process_tree(child: &mut ManagedChild) -> Result<ExitStatus, ShellError> {
    child
        .terminate(Duration::from_millis(150))
        .await
        .map_err(ShellError::Wait)
}

fn status_to_code(status: ExitStatus) -> i32 {
    status.code().unwrap_or_else(|| {
        #[cfg(unix)]
        {
            use std::os::unix::process::ExitStatusExt;
            status.signal().map(|signal| 128 + signal).unwrap_or(-1)
        }
        #[cfg(not(unix))]
        {
            -1
        }
    })
}

fn spawn_drain_channel<R>(
    reader: R,
    live: Option<crate::tool::ToolOutputStreams>,
    stream: agena_domain::CommandOutputStream,
) -> tokio::task::JoinHandle<io::Result<CapturedStream>>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        let capture = match live {
            Some(live) => {
                let reader = LiveOutputReader {
                    reader,
                    live,
                    stream,
                    decoder: Utf8StreamDecoder::new(),
                };
                read_stream_head_tail(reader, MAX_CAPTURE_BYTES_PER_STREAM).await?
            }
            None => read_stream_head_tail(reader, MAX_CAPTURE_BYTES_PER_STREAM).await?,
        };
        let stats = CaptureStats {
            observed_bytes: capture.observed_bytes,
            truncated: capture.truncated,
        };
        let text = capture.into_utf8_lossy_with_marker(
            "\n[output truncated: retained beginning and end within 1 MiB]\n",
        );
        Ok(CapturedStream { text, stats })
    })
}

/// Tee new bytes to the live output before the bounded capture discards them.
struct LiveOutputReader<R> {
    reader: R,
    live: crate::tool::ToolOutputStreams,
    stream: agena_domain::CommandOutputStream,
    decoder: Utf8StreamDecoder,
}

impl<R: AsyncRead + Unpin> AsyncRead for LiveOutputReader<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        let start = buffer.filled().len();
        let has_capacity = buffer.remaining() != 0;
        let result = ready!(Pin::new(&mut this.reader).poll_read(cx, buffer));
        if let Err(error) = &result {
            this.live.record_loss(
                agena_domain::ContentKind::Log,
                0,
                &format!("output pipe read failed: {error}"),
            );
        } else if has_capacity {
            let bytes = &buffer.filled()[start..];
            let text = if bytes.is_empty() {
                this.decoder.finish()
            } else {
                this.decoder.push(bytes)
            };
            if !text.is_empty()
                && let Err(error) = this.live.try_log(this.stream.clone(), &text)
            {
                this.live.record_loss(
                    agena_domain::ContentKind::Log,
                    text.len(),
                    &error.to_string(),
                );
            }
        }
        Poll::Ready(result)
    }
}

async fn collect_drains(
    mut stdout_handle: Option<tokio::task::JoinHandle<io::Result<CapturedStream>>>,
    mut stderr_handle: Option<tokio::task::JoinHandle<io::Result<CapturedStream>>>,
) -> Result<(CapturedStream, CapturedStream), ShellError> {
    let stdout_abort = stdout_handle
        .as_ref()
        .map(tokio::task::JoinHandle::abort_handle);
    let stderr_abort = stderr_handle
        .as_ref()
        .map(tokio::task::JoinHandle::abort_handle);
    match tokio::time::timeout(Duration::from_secs(2), async {
        let stdout = async {
            match stdout_handle.as_mut() {
                Some(handle) => handle.await,
                None => Ok(Ok(CapturedStream::default())),
            }
        };
        let stderr = async {
            match stderr_handle.as_mut() {
                Some(handle) => handle.await,
                None => Ok(Ok(CapturedStream::default())),
            }
        };
        tokio::join!(stdout, stderr)
    })
    .await
    {
        Ok((stdout, stderr)) => {
            let mut failures = Vec::new();
            let stdout = match stdout {
                Ok(Ok(output)) => Some(output),
                Ok(Err(error)) => {
                    failures.push(agena_failure::diagnostic::format_error_chain_with_context(
                        "failed to drain shell stdout",
                        &error,
                    ));
                    None
                }
                Err(error) => {
                    failures.push(agena_failure::diagnostic::format_error_chain_with_context(
                        "shell stdout drain task failed",
                        &error,
                    ));
                    None
                }
            };
            let stderr = match stderr {
                Ok(Ok(output)) => Some(output),
                Ok(Err(error)) => {
                    failures.push(agena_failure::diagnostic::format_error_chain_with_context(
                        "failed to drain shell stderr",
                        &error,
                    ));
                    None
                }
                Err(error) => {
                    failures.push(agena_failure::diagnostic::format_error_chain_with_context(
                        "shell stderr drain task failed",
                        &error,
                    ));
                    None
                }
            };
            if failures.is_empty() {
                Ok((
                    stdout.expect("stdout is present when no drain failure was recorded"),
                    stderr.expect("stderr is present when no drain failure was recorded"),
                ))
            } else {
                Err(ShellError::Wait(io::Error::other(
                    failures.join("; additionally, "),
                )))
            }
        }
        Err(timeout_error) => {
            if let Some(abort) = stdout_abort {
                abort.abort();
            }
            if let Some(abort) = stderr_abort {
                abort.abort();
            }
            let mut diagnostic = agena_failure::diagnostic::format_error_chain_with_context(
                "shell output drains did not stop within 2 seconds after process termination",
                &timeout_error,
            );
            for (stream, task) in [
                ("stdout", stdout_handle.take()),
                ("stderr", stderr_handle.take()),
            ] {
                if let Some(task) = task
                    && let Err(error) = task.await
                    && !error.is_cancelled()
                {
                    diagnostic.push_str("; additionally, ");
                    diagnostic.push_str(
                        &agena_failure::diagnostic::format_error_chain_with_context(
                            format!("shell {stream} drain did not stop cleanly after abort"),
                            &error,
                        ),
                    );
                }
            }
            Err(ShellError::Wait(io::Error::new(
                io::ErrorKind::TimedOut,
                diagnostic,
            )))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agena_domain::CommandOutputStream;

    #[tokio::test]
    async fn capture_and_preview_preserve_utf8_and_the_observed_byte_count() {
        let half = MAX_CAPTURE_BYTES_PER_STREAM / 2;
        let input = format!(
            "{}🙂{}界{}",
            "a".repeat(half - 1),
            "b".repeat(20_000),
            "z".repeat(half - 1)
        );
        let expected_bytes = input.len();
        let captured = spawn_drain_channel(
            std::io::Cursor::new(input.into_bytes()),
            None,
            CommandOutputStream::Stdout,
        )
        .await
        .unwrap()
        .unwrap();
        assert_eq!(captured.stats.observed_bytes, expected_bytes);
        assert!(captured.stats.truncated);
        assert!(!captured.text.contains(char::REPLACEMENT_CHARACTER));
        assert!(captured.text.starts_with('a') && captured.text.ends_with('z'));

        let execution = ForegroundShellOutput {
            output: ShellOutput {
                exit_code: 0,
                stdout: String::new(),
                stderr: String::new(),
                aggregated_output: captured.text,
                duration: Duration::ZERO,
                timed_out: false,
            },
            stdout: captured.stats,
            stderr: CaptureStats {
                observed_bytes: 12,
                truncated: false,
            },
        };
        let notice = format!(
            "Observed {} bytes across stdout and stderr",
            expected_bytes + 12
        );
        for text in [&execution.output.aggregated_output, "Shortened by a hook"] {
            let (preview, truncated) = execution.preview(text, Some(1024));
            assert!(truncated);
            assert!(preview.contains(&notice));
            assert!(agena_domain::text::json_escaped_len(&preview) <= 768);
            assert!(!preview.contains(char::REPLACEMENT_CHARACTER));
        }
    }
}
