//! Cross-platform Tokio subprocess lifecycle policy.
//!
//! `process-wrap` supplies the OS integration: Unix process groups, Windows
//! Job Objects, and Tokio kill-on-drop. Agena adds one small policy layer so
//! every long-lived child uses the same wrappers and bounded termination.

use std::io;
use std::process::{ExitStatus, Output, Stdio};
use std::time::Duration;

pub mod blocking;
pub mod bounded_io;
pub mod macos_privacy_boundary;
pub mod pinned_dns;
pub mod pty;
pub mod sandbox;
pub mod sandbox_browser;
pub mod sandbox_check;
pub mod sandbox_file;
pub mod sandbox_http;
pub mod sandbox_tcp;
pub mod shell;
#[cfg(unix)]
mod unix;
pub mod worker;
mod worker_ipc;

#[cfg(windows)]
use process_wrap::tokio::JobObject;
#[cfg(unix)]
use process_wrap::tokio::ProcessSession;
use process_wrap::tokio::{ChildWrapper, CommandWrap, KillOnDrop};
use tokio::io::{AsyncRead, AsyncWriteExt};
use tokio::process::{ChildStderr, ChildStdin, ChildStdout, Command};

fn process_tree_is_finished(error: &io::Error, initial_id: Option<u32>) -> bool {
    #[cfg(not(target_os = "macos"))]
    let _ = initial_id;
    if matches!(
        error.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::InvalidInput
    ) {
        return true;
    }

    // macOS maps killpg(2)'s ESRCH to `Uncategorized`, so checking only the
    // portable ErrorKind turns an already-empty process group into a false
    // termination failure after the direct child has been reaped.
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ESRCH) {
        return true;
    }

    // Darwin can retain an all-zombie group after the leader is reaped and
    // report EPERM instead of ESRCH. Accept that only after bounded metadata
    // inspection proves no live members remain; errors preserve the original
    // failure. The initial ID survives Tokio clearing Child::id() after exit.
    #[cfg(target_os = "macos")]
    if error.raw_os_error() == Some(libc::EPERM)
        && let Some(group) = initial_id.and_then(|id| libc::pid_t::try_from(id).ok())
        && group > 1
        && matches!(unix::zombie_only_group(group), Ok(true))
    {
        return true;
    }

    false
}

/// Apply Agena's standard process-tree wrappers to a configured command.
///
/// This is public so transports such as `rmcp`, which already accept a
/// `CommandWrap`, can keep ownership of their own child while sharing the
/// exact same process-tree behavior.
pub fn wrap_command(
    #[cfg_attr(not(unix), allow(unused_mut))] mut command: Command,
) -> CommandWrap {
    #[cfg(unix)]
    unix::install_parent_death_guard(command.as_std_mut());
    let mut command = CommandWrap::from(command);
    command.wrap(KillOnDrop);
    #[cfg(unix)]
    command.wrap(ProcessSession);
    #[cfg(windows)]
    command.wrap(JobObject);
    command
}

/// Spawn a configured Tokio command as one managed process tree.
pub fn spawn(command: Command) -> io::Result<ManagedChild> {
    let inner = wrap_command(command).spawn()?;
    Ok(ManagedChild {
        initial_id: inner.id(),
        inner,
        tree_killed: false,
    })
}

async fn read_bounded<R>(reader: R, maximum_bytes: usize) -> io::Result<(Vec<u8>, bool)>
where
    R: AsyncRead + Unpin,
{
    let capture = bounded_io::read_stream_head(reader, maximum_bytes).await?;
    Ok((capture.bytes, capture.truncated))
}

/// Run a non-interactive command with bounded stdout/stderr and a process-tree
/// timeout. Both streams continue to be drained after reaching the limit so a
/// noisy child cannot deadlock on a full pipe.
pub async fn output(
    command: Command,
    deadline: Duration,
    maximum_bytes_per_stream: usize,
) -> io::Result<Output> {
    output_inner(command, None, deadline, maximum_bytes_per_stream, None)
        .await?
        .require_complete(maximum_bytes_per_stream)
}

/// Send structured input over stdin instead of exposing it in argv. Input
/// delivery and process completion share the same deadline; stdout/stderr are
/// drained concurrently. Callers bound the request size before invoking this.
pub async fn output_with_input(
    command: Command,
    input: &[u8],
    deadline: Duration,
    maximum_bytes_per_stream: usize,
) -> io::Result<Output> {
    output_inner(
        command,
        Some(ProcessInput {
            bytes: input,
            required: true,
        }),
        deadline,
        maximum_bytes_per_stream,
        None,
    )
    .await?
    .require_complete(maximum_bytes_per_stream)
}

/// Cooperatively cancel a process while keeping ownership until termination
/// and reaping complete. Mutation callers must await this future before releasing
/// their write lock; cancelling the token must not drop the running future.
pub async fn output_with_input_cancellable(
    command: Command,
    input: &[u8],
    deadline: Duration,
    maximum_bytes_per_stream: usize,
    cancellation: Option<tokio_util::sync::CancellationToken>,
) -> io::Result<Output> {
    output_inner(
        command,
        Some(ProcessInput {
            bytes: input,
            required: true,
        }),
        deadline,
        maximum_bytes_per_stream,
        cancellation,
    )
    .await?
    .require_complete(maximum_bytes_per_stream)
}

/// Run a command that may deliberately finish without reading the event on stdin.
pub async fn output_with_optional_input_cancellable(
    command: Command,
    input: &[u8],
    deadline: Duration,
    maximum_bytes_per_stream: usize,
    cancellation: Option<tokio_util::sync::CancellationToken>,
) -> io::Result<Output> {
    capture_output(
        command,
        input,
        deadline,
        maximum_bytes_per_stream,
        cancellation,
    )
    .await?
    .require_complete(maximum_bytes_per_stream)
}

pub struct CapturedOutput {
    pub output: Output,
    pub stdout_truncated: bool,
    pub stderr_truncated: bool,
}

impl CapturedOutput {
    fn require_complete(self, maximum_bytes_per_stream: usize) -> io::Result<Output> {
        if self.stdout_truncated || self.stderr_truncated {
            return Err(io::Error::new(
                io::ErrorKind::FileTooLarge,
                format!("process output exceeded {maximum_bytes_per_stream} bytes per stream"),
            ));
        }
        Ok(self.output)
    }
}

/// Drain both pipes and report truncation to callers that can display partial output.
pub async fn capture_output(
    command: Command,
    input: &[u8],
    deadline: Duration,
    maximum_bytes_per_stream: usize,
    cancellation: Option<tokio_util::sync::CancellationToken>,
) -> io::Result<CapturedOutput> {
    output_inner(
        command,
        Some(ProcessInput {
            bytes: input,
            required: false,
        }),
        deadline,
        maximum_bytes_per_stream,
        cancellation,
    )
    .await
}

#[derive(Clone, Copy)]
struct ProcessInput<'a> {
    bytes: &'a [u8],
    required: bool,
}

async fn output_inner(
    mut command: Command,
    input: Option<ProcessInput<'_>>,
    deadline: Duration,
    maximum_bytes_per_stream: usize,
    cancellation: Option<tokio_util::sync::CancellationToken>,
) -> io::Result<CapturedOutput> {
    if cancellation
        .as_ref()
        .is_some_and(|token| token.is_cancelled())
    {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "managed process cancelled before start",
        ));
    }
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    if input.is_some() {
        command.stdin(Stdio::piped());
    }
    let mut child = spawn(command)?;
    let stdin = child.stdin().take();
    let stdout = child
        .stdout()
        .take()
        .ok_or_else(|| io::Error::other("managed child stdout is unavailable"))?;
    let stderr = child
        .stderr()
        .take()
        .ok_or_else(|| io::Error::other("managed child stderr is unavailable"))?;

    // Dropping pipe futures does not detach reader/writer tasks. Keep the
    // child outside this scope so cancellation proceeds through terminate/reap.
    let collected = {
        let completion = async {
            let (wait, write) = tokio::join!(
                async {
                    let status = child.wait().await?;
                    // A descendant can retain stdin/out/err after its parent exits.
                    // Kill the tree before waiting for the writer or EOF readers.
                    child.start_kill()?;
                    Ok::<_, io::Error>(status)
                },
                async {
                    if let Some(input) = input {
                        let mut stdin = stdin.ok_or_else(|| {
                            io::Error::other("managed child stdin is unavailable")
                        })?;
                        stdin.write_all(input.bytes).await?;
                        stdin.shutdown().await?;
                    }
                    Ok::<_, io::Error>(())
                }
            );
            let status = wait?;
            // Preserve the exit status of failed children. For event handlers,
            // a closed input pipe also permits success without consuming stdin.
            if status.success()
                && let Err(error) = write
                && (error.kind() != io::ErrorKind::BrokenPipe
                    || input.is_some_and(|input| input.required))
            {
                return Err(error);
            }
            Ok::<_, io::Error>(status)
        };
        let operation = tokio::time::timeout(deadline, async {
            tokio::try_join!(
                completion,
                read_bounded(stdout, maximum_bytes_per_stream),
                read_bounded(stderr, maximum_bytes_per_stream)
            )
        });
        tokio::select! {
            biased;
            _ = async {
                if let Some(token) = &cancellation {
                    token.cancelled().await;
                } else {
                    std::future::pending::<()>().await;
                }
            } => Ok(Err(io::Error::new(io::ErrorKind::Interrupted, "managed process cancelled"))),
            result = operation => result,
        }
    };
    let (status, (stdout, stdout_exceeded), (stderr, stderr_exceeded)) = match collected {
        Ok(Ok(result)) => result,
        result => {
            let error = match result {
                Ok(Err(error)) => error,
                Err(error) => io::Error::new(
                    io::ErrorKind::TimedOut,
                    format!("managed process timed out: {error}"),
                ),
                Ok(Ok(_)) => unreachable!(),
            };
            if let Err(termination) = child.terminate(Duration::from_millis(100)).await {
                return Err(io::Error::new(
                    error.kind(),
                    format!(
                        "{error}; additionally, failed to terminate process tree: {termination}"
                    ),
                ));
            }
            return Err(error);
        }
    };

    Ok(CapturedOutput {
        output: Output {
            status,
            stdout,
            stderr,
        },
        stdout_truncated: stdout_exceeded,
        stderr_truncated: stderr_exceeded,
    })
}

/// A child whose signals target the complete Unix process group or Windows
/// Job Object. Dropping the handle requests a non-blocking tree kill.
#[derive(Debug)]
pub struct ManagedChild {
    inner: Box<dyn ChildWrapper>,
    initial_id: Option<u32>,
    tree_killed: bool,
}

impl ManagedChild {
    pub fn id(&self) -> Option<u32> {
        self.inner.id()
    }

    pub fn stdin(&mut self) -> &mut Option<ChildStdin> {
        self.inner.stdin()
    }

    pub fn stdout(&mut self) -> &mut Option<ChildStdout> {
        self.inner.stdout()
    }

    pub fn stderr(&mut self) -> &mut Option<ChildStderr> {
        self.inner.stderr()
    }

    pub fn try_wait(&mut self) -> io::Result<Option<ExitStatus>> {
        self.inner.try_wait()
    }

    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        self.inner.wait().await
    }

    /// Request immediate termination of the entire process tree.
    pub fn start_kill(&mut self) -> io::Result<()> {
        if self.tree_killed {
            return Ok(());
        }
        match self.inner.start_kill() {
            Ok(()) => {
                self.tree_killed = true;
                Ok(())
            }
            Err(error)
                if process_tree_is_finished(&error, self.initial_id)
                    && matches!(self.inner.try_wait(), Ok(Some(_))) =>
            {
                // Killing an already-reaped process tree is idempotent.
                self.tree_killed = true;
                Ok(())
            }
            Err(error) => Err(error),
        }
    }

    /// Give the process tree a short graceful window, then force-kill and
    /// reap it. The deadline prevents shutdown from waiting forever.
    pub async fn terminate(&mut self, grace: Duration) -> io::Result<ExitStatus> {
        #[cfg(unix)]
        let graceful_signal_error = self.inner.signal(libc::SIGTERM).err();
        #[cfg(not(unix))]
        let graceful_signal_error = self.start_kill().err();

        match tokio::time::timeout(grace, self.inner.wait()).await {
            Ok(status) => {
                let status = status.map_err(|wait_error| {
                    if let Some(signal_error) = graceful_signal_error {
                        io::Error::other(format!(
                            "failed to wait for the process after graceful termination failed: {wait_error}; additionally, failed to signal the process tree: {signal_error}"
                        ))
                    } else {
                        wait_error
                    }
                })?;
                // The direct child may exit on SIGTERM while a descendant in
                // the same group ignores it. A final group/job kill closes
                // that race; an already-empty group simply returns ESRCH.
                self.start_kill().map_err(|error| {
                    io::Error::new(
                        error.kind(),
                        format!("cleanup after graceful leader exit failed: {error}"),
                    )
                })?;
                Ok(status)
            }
            Err(timeout_error) => {
                self.start_kill().map_err(|kill_error| {
                    let mut diagnostic = format!(
                        "failed to force-kill the process tree after the graceful termination window expired: {kill_error}; termination timeout: {timeout_error}"
                    );
                    if let Some(signal_error) = graceful_signal_error {
                        diagnostic.push_str(&format!(
                            "; additionally, failed to send the graceful termination signal: {signal_error}"
                        ));
                    }
                    io::Error::other(diagnostic)
                })?;
                tokio::time::timeout(Duration::from_secs(2), self.inner.wait()).await
                    .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "process tree was killed but reaping exceeded two seconds"))?
                    .map_err(|wait_error| {
                    io::Error::other(format!(
                        "failed to reap the force-killed process tree: {wait_error}; graceful termination timeout: {timeout_error}"
                    ))
                })
            }
        }
    }
}

impl Drop for ManagedChild {
    fn drop(&mut self) {
        // The wrapper translates this to killpg(2) or TerminateJobObject,
        // unlike Tokio's raw Child kill-on-drop which only targets one PID.
        if let Err(error) = self.start_kill()
            && !process_tree_is_finished(&error, self.initial_id)
        {
            tracing::error!(
                error = %error,
                "failed to kill a managed process tree while dropping its handle"
            );
        }
    }
}

// Process lifecycle has effects that cannot be verified with a fake Child:
// OS pipes, exit statuses, byte limits and group-kill deadlines. These use
// real short-lived processes and avoid touching the user's shell environment.
#[cfg(all(test, unix))]
mod process_contract_tests {
    use super::*;
    use std::{io::ErrorKind, time::Instant};

    fn shell(script: &str) -> Command {
        let mut command = Command::new("sh");
        command.arg("-c").arg(script).stdin(Stdio::null());
        command
    }

    #[tokio::test]
    async fn real_child_stdout_stderr_and_nonzero_exit_remain_independent() {
        let result = output(
            shell("printf 'good-out'; printf 'useful-error' >&2; exit 23"),
            Duration::from_secs(5),
            512,
        )
        .await
        .unwrap();
        assert_eq!(result.status.code(), Some(23));
        assert_eq!(result.stdout, b"good-out");
        assert_eq!(result.stderr, b"useful-error");
    }

    #[tokio::test]
    async fn real_stdin_round_trip_and_empty_input_do_not_deadlock() {
        for input in [b"hello\nworld\n".as_slice(), b"".as_slice()] {
            let result = output_with_input(shell("cat"), input, Duration::from_secs(5), 512)
                .await
                .unwrap();
            assert!(result.status.success());
            assert_eq!(result.stdout, input);
            assert!(result.stderr.is_empty());
        }
    }

    #[tokio::test]
    async fn pre_cancelled_output_does_not_start_a_process() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("started");
        let mut command = shell("printf started > \"$1\"");
        command.arg("cancelled-fixture").arg(&marker);
        let cancellation = tokio_util::sync::CancellationToken::new();
        cancellation.cancel();
        let error = output_with_input_cancellable(
            command,
            b"{}",
            Duration::from_secs(5),
            512,
            Some(cancellation),
        )
        .await
        .unwrap_err();
        assert_eq!(error.kind(), ErrorKind::Interrupted);
        assert!(!marker.exists());
    }

    #[tokio::test]
    async fn cooperative_cancellation_reaps_child_tree_before_returning() {
        let dir = tempfile::tempdir().unwrap();
        let leader_path = dir.path().join("leader.pid");
        let descendant_path = dir.path().join("descendant.pid");
        let cleanup_path = dir.path().join("cleanup.complete");
        let mut command = shell(
            r#"
child=
trap 'kill -KILL "$child" 2>/dev/null; wait "$child" 2>/dev/null; printf done > "$3"; exit 0' TERM
sh -c 'trap "" TERM; printf "%s" "$$" > "$1"; while :; do :; done' child "$2" &
child=$!
printf '%s' "$$" > "$1"
wait "$child"
"#,
        );
        command
            .arg("cancellation-fixture")
            .arg(&leader_path)
            .arg(&descendant_path)
            .arg(&cleanup_path);
        let cancellation = tokio_util::sync::CancellationToken::new();
        let child_cancellation = cancellation.clone();
        let task = tokio::spawn(async move {
            output_with_input_cancellable(
                command,
                b"{}",
                Duration::from_secs(10),
                512,
                Some(child_cancellation),
            )
            .await
        });
        let ready = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let leader = tokio::fs::read_to_string(&leader_path)
                    .await
                    .ok()
                    .and_then(|value| value.parse::<libc::pid_t>().ok());
                let descendant = tokio::fs::read_to_string(&descendant_path)
                    .await
                    .ok()
                    .and_then(|value| value.parse::<libc::pid_t>().ok());
                if let (Some(leader), Some(descendant)) = (leader, descendant) {
                    break (leader, descendant);
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        // Always clean up the fixture, including a readiness failure.
        cancellation.cancel();
        let error = tokio::time::timeout(Duration::from_secs(4), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap_err();
        let (leader, descendant) = ready.expect("child process tree did not become ready");
        assert_eq!(error.kind(), ErrorKind::Interrupted, "{error}");
        assert_eq!(std::fs::read(&cleanup_path).unwrap(), b"done");
        for pid in [leader, descendant] {
            // A zero signal only probes existence. Both were reaped before the
            // cancellable runner returned, so neither PID may still be live.
            assert_eq!(
                unsafe { libc::kill(pid, 0) },
                -1,
                "process {pid} survived cancellation"
            );
            assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
        }
    }

    #[tokio::test]
    async fn real_output_limits_fail_instead_of_returning_truncated_success() {
        let too_large = output(shell("yes x | head -c 8192"), Duration::from_secs(5), 128)
            .await
            .unwrap_err();
        assert_eq!(too_large.kind(), ErrorKind::FileTooLarge, "{too_large}");
        assert!(too_large.to_string().contains("128"));

        let captured = capture_output(
            shell("printf 123456; printf err >&2; exit 3"),
            b"",
            Duration::from_secs(5),
            4,
            None,
        )
        .await
        .unwrap();
        assert_eq!(captured.output.status.code(), Some(3));
        assert_eq!(captured.output.stdout, b"1234");
        assert_eq!(captured.output.stderr, b"err");
        assert!(captured.stdout_truncated);
        assert!(!captured.stderr_truncated);
    }

    #[tokio::test]
    async fn hung_real_process_has_a_bounded_deadline() {
        let began = Instant::now();
        let timed_out = output(shell("sleep 5"), Duration::from_millis(80), 512)
            .await
            .unwrap_err();
        assert_eq!(timed_out.kind(), ErrorKind::TimedOut, "{timed_out}");
        assert!(
            began.elapsed() < Duration::from_secs(3),
            "process timeout did not bound cleanup"
        );
    }

    #[cfg(target_os = "linux")]
    #[tokio::test]
    async fn linux_parent_death_signal_terminates_managed_child_when_parent_exits() {
        use std::os::unix::process::ExitStatusExt;

        // Normal short-lived wrapped children still run and exit cleanly.
        let quick = output(shell("printf ok"), Duration::from_secs(5), 256)
            .await
            .unwrap();
        assert!(quick.status.success());
        assert_eq!(quick.stdout, b"ok");

        // Linux PR_SET_PDEATHSIG delivers SIGTERM when the spawning parent
        // thread exits. Spawn a managed child on a dedicated OS thread, wait
        // until it is running, let that thread exit, and assert SIGTERM.
        let dir = tempfile::tempdir().unwrap();
        let ready_path = dir.path().join("ready");
        let child_ready_path = ready_path.clone();
        let handle = tokio::runtime::Handle::current();
        let (child_tx, child_rx) = std::sync::mpsc::channel();
        let (exit_tx, exit_rx) = std::sync::mpsc::channel::<()>();

        let spawner = std::thread::spawn(move || {
            let _guard = handle.enter();
            let mut command = shell("printf ready > \"$1\"; exec sleep 30");
            command.arg("pdeath-fixture").arg(&child_ready_path);
            let child = spawn(command).expect("spawn managed child");
            child_tx.send(child).expect("send child handle");
            let _ = exit_rx.recv();
        });

        let mut child = child_rx.recv().expect("receive child handle");
        let ready = tokio::time::timeout(Duration::from_secs(3), async {
            while !tokio::fs::try_exists(&ready_path).await.unwrap_or(false) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await;
        let _ = exit_tx.send(());
        spawner.join().expect("join spawner thread");
        ready.expect("managed child did not become ready");

        let status = tokio::time::timeout(Duration::from_secs(3), child.wait())
            .await
            .expect("managed child did not exit after parent thread died")
            .expect("wait on managed child");
        assert_eq!(status.signal(), Some(libc::SIGTERM));
    }
}
