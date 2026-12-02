//! Stdio transport — spawn an LSP server child and exchange Content-Length
//! framed JSON-RPC over its stdin/stdout. stderr is line-tee'd to tracing
//! so server logs land in the agena log without interfering with framing.

use std::collections::{HashMap, VecDeque};
use std::path::Path;
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use agena_domain::text::truncate_utf8_prefix;
use agena_process::ManagedChild;
use agena_process::bounded_io::drain_segmented_utf8;
use agena_process::sandbox::{SandboxPolicy, wrap_tokio_command};
use agena_stdio_codec::ContentLengthCodec;
use async_trait::async_trait;
use bytes::Bytes;
use futures_util::{SinkExt as _, StreamExt as _};
use serde_json::Value;
use tokio::io::AsyncRead;
use tokio::process::Command;
use tokio::sync::{Mutex, mpsc, watch};
use tokio_util::codec::{FramedRead, FramedWrite};

use crate::error::{LspError, LspResult};
use crate::protocol::InboundMessage;

use super::LspTransport;

/// Stdio transport for an LSP server.
pub struct StdioTransport {
    server_name: String,
    writer: mpsc::Sender<WriteRequest>,
    inbox: Mutex<mpsc::Receiver<LspResult<InboundMessage>>>,
    child: Arc<Mutex<Option<ManagedChild>>>,
    alive: Arc<AtomicBool>,
}

struct WriteRequest {
    body: Bytes,
    completion: tokio::sync::oneshot::Sender<LspResult<()>>,
}

const MAX_FRAME_BYTES: usize = 16 * 1024 * 1024;
const WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_STDERR_LINES: usize = 16;
const MAX_STDERR_BYTES: usize = 2048;
const MAX_STDERR_LINE_BYTES: usize = 512;
const STDERR_DRAIN_WAIT: Duration = Duration::from_millis(150);
const EXIT_STATUS_POLL_WAIT: Duration = Duration::from_millis(15);
const EXIT_STATUS_POLL_ATTEMPTS: usize = 4;
static JSON_WORKERS: agena_async::BlockingPool = agena_async::BlockingPool::new(2);

#[derive(Default)]
struct StderrTail {
    lines: VecDeque<String>,
    bytes: usize,
}

impl StderrTail {
    fn push(&mut self, line: &str) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return;
        }
        let entry = truncate_utf8_prefix(trimmed, MAX_STDERR_LINE_BYTES)
            .text
            .to_owned();
        self.bytes += entry.len();
        self.lines.push_back(entry);
        while self.lines.len() > MAX_STDERR_LINES
            || (self.bytes > MAX_STDERR_BYTES && self.lines.len() > 1)
        {
            if let Some(removed) = self.lines.pop_front() {
                self.bytes = self.bytes.saturating_sub(removed.len());
            }
        }
    }

    fn summary(&self) -> String {
        self.lines.iter().cloned().collect::<Vec<_>>().join(" | ")
    }
}

impl StdioTransport {
    pub async fn spawn(
        name: &str,
        command: &str,
        args: &[String],
        env: &HashMap<String, String>,
        cwd: Option<&Path>,
        sandbox: &SandboxPolicy,
    ) -> LspResult<Arc<Self>> {
        let mut cmd = Command::new(command);
        cmd.args(args);
        if let Some(cwd) = cwd {
            cmd.current_dir(cwd);
        }
        for (k, v) in env {
            cmd.env(k, v);
        }
        wrap_tokio_command(&mut cmd, sandbox)?;
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = agena_process::spawn(cmd)?;
        let stdin = child
            .stdin()
            .take()
            .ok_or_else(|| LspError::Transport("child stdin closed".into()))?;
        let stdout = child
            .stdout()
            .take()
            .ok_or_else(|| LspError::Transport("child stdout closed".into()))?;
        let stderr = child
            .stderr()
            .take()
            .ok_or_else(|| LspError::Transport("child stderr closed".into()))?;

        let child = Arc::new(Mutex::new(Some(child)));
        let alive = Arc::new(AtomicBool::new(true));
        let stderr_tail = Arc::new(StdMutex::new(StderrTail::default()));
        let (stderr_done_tx, stderr_done_rx) = watch::channel(false);

        let (tx, rx) = mpsc::channel(256);
        spawn_stderr_reader(
            name.to_string(),
            stderr,
            Arc::clone(&stderr_tail),
            stderr_done_tx,
        );
        spawn_stdout_reader(
            name.to_string(),
            stdout,
            tx.clone(),
            Arc::clone(&child),
            Arc::clone(&alive),
            stderr_tail,
            stderr_done_rx,
        );

        let (writer, mut writes) = mpsc::channel::<WriteRequest>(64);
        tokio::spawn(async move {
            let mut stdin = FramedWrite::new(stdin, ContentLengthCodec::new(MAX_FRAME_BYTES));
            while let Some(request) = writes.recv().await {
                let result = tokio::time::timeout(WRITE_TIMEOUT, stdin.send(request.body))
                    .await
                    .map_err(|error| {
                        LspError::Transport(
                            agena_failure::diagnostic::format_error_chain_with_context(
                                "child stdin write timed out",
                                &error,
                            ),
                        )
                    })
                    .and_then(|result| result.map_err(|error| LspError::transport_error(&error)));
                let failed = result.is_err();
                if request.completion.send(result).is_err() {
                    tracing::debug!(
                        "LSP write result receiver was dropped before completion could be delivered"
                    );
                }
                if failed {
                    break;
                }
            }
        });

        Ok(Arc::new(Self {
            server_name: name.to_string(),
            writer,
            inbox: Mutex::new(rx),
            child,
            alive,
        }))
    }

    pub fn name(&self) -> &str {
        &self.server_name
    }
}

#[async_trait]
impl LspTransport for StdioTransport {
    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::Acquire) && !self.writer.is_closed()
    }

    async fn send(&self, payload: Value) -> LspResult<()> {
        let body = JSON_WORKERS
            .run(move || serde_json::to_vec(&payload))
            .await
            .map_err(|error| LspError::transport_error(&error))??;
        // Reject a locally oversized frame before it reaches the writer.
        // The peer and its framing state are still usable.
        if body.len() > MAX_FRAME_BYTES {
            return Err(LspError::MessageTooLarge {
                actual: body.len(),
                limit: MAX_FRAME_BYTES,
            });
        }
        let body = Bytes::from(body);
        let (completion, result) = tokio::sync::oneshot::channel();
        self.writer
            .send(WriteRequest { body, completion })
            .await
            .map_err(|error| {
                LspError::transport_closed("failed to enqueue an outbound LSP stdio frame", &error)
            })?;
        result.await.map_err(|error| {
            LspError::transport_closed(
                "LSP stdio writer exited before confirming the outbound frame",
                &error,
            )
        })?
    }

    async fn recv(&self) -> LspResult<InboundMessage> {
        let mut g = self.inbox.lock().await;
        g.recv().await.unwrap_or_else(|| {
            Err(LspError::transport_closed_without_source(
                "LSP stdio reader channel closed before another frame arrived",
            ))
        })
    }

    async fn close(&self) -> LspResult<()> {
        self.alive.store(false, Ordering::Release);
        let child = self.child.lock().await.take();
        if let Some(mut child) = child {
            child
                .terminate(std::time::Duration::from_millis(250))
                .await
                .map_err(|error| LspError::transport_error(&error))?;
        }
        Ok(())
    }
}

fn spawn_stdout_reader(
    name: String,
    stdout: tokio::process::ChildStdout,
    tx: mpsc::Sender<LspResult<InboundMessage>>,
    child: Arc<Mutex<Option<ManagedChild>>>,
    alive: Arc<AtomicBool>,
    stderr_tail: Arc<StdMutex<StderrTail>>,
    mut stderr_done: watch::Receiver<bool>,
) {
    tokio::spawn(async move {
        let mut reader = FramedRead::new(stdout, ContentLengthCodec::new(MAX_FRAME_BYTES));
        while let Some(frame) = reader.next().await {
            tokio::task::consume_budget().await;
            let body = match frame {
                Ok(body) => body,
                Err(error) => {
                    alive.store(false, Ordering::Release);
                    if tx
                        .send(Err(LspError::protocol_error(&error)))
                        .await
                        .is_err()
                    {
                        tracing::debug!(
                            server = %name,
                            "LSP frame decode failure could not be delivered because the receiver closed"
                        );
                    }
                    return;
                }
            };
            let decoded = if body.len() > 64 * 1024 {
                JSON_WORKERS
                    .run(move || serde_json::from_slice(body.as_ref()))
                    .await
                    .map_err(|error| LspError::transport_error(&error))
                    .and_then(|result| result.map_err(|error| LspError::protocol_error(&error)))
            } else {
                serde_json::from_slice(body.as_ref())
                    .map_err(|error| LspError::protocol_error(&error))
            };
            let value = match decoded {
                Ok(value) => value,
                Err(error) => {
                    alive.store(false, Ordering::Release);
                    if tx.send(Err(error)).await.is_err() {
                        tracing::debug!(
                            server = %name,
                            "LSP JSON decode failure could not be delivered because the receiver closed"
                        );
                    }
                    return;
                }
            };
            match InboundMessage::from_value(value) {
                Ok(message) => {
                    if tx.send(Ok(message)).await.is_err() {
                        return;
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        target: "agena_lsp::stdio",
                        server = %name,
                        "failed to classify inbound frame: {error}"
                    );
                }
            }
        }
        alive.store(false, Ordering::Release);
        let stderr = drain_stderr_tail(&stderr_tail, &mut stderr_done).await;
        let status = inspect_exit_status(&child).await;
        let message = format_eof_diagnostic(&name, status, &stderr);
        if let Err(error) = tx
            .send(Err(LspError::transport_closed_without_source(message)))
            .await
        {
            tracing::debug!(
                target: "agena_lsp::stdio",
                server = %name,
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "failed to report LSP stdio EOF because the client receiver was closed",
                    &error,
                ),
                "LSP stdio EOF notification was not delivered"
            );
        }
    });
}

fn spawn_stderr_reader(
    name: String,
    stderr: impl AsyncRead + Unpin + Send + 'static,
    stderr_tail: Arc<StdMutex<StderrTail>>,
    stderr_done: watch::Sender<bool>,
) {
    tokio::spawn(async move {
        let result = drain_segmented_utf8(stderr, MAX_STDERR_LINE_BYTES, |segment| {
            if let Ok(mut tail) = stderr_tail.lock() {
                tail.push(&segment.text);
            }
            tracing::debug!(
                target: "agena_lsp::stderr",
                server = %name,
                continuation = segment.continuation,
                continues = segment.continues,
                "{}",
                segment.text
            );
        })
        .await;
        if let Err(error) = result {
            tracing::debug!(target: "agena_lsp::stderr", server = %name, %error, "stderr read failed");
        }
        let _ = stderr_done.send(true);
    });
}

async fn drain_stderr_tail(
    stderr_tail: &Arc<StdMutex<StderrTail>>,
    stderr_done: &mut watch::Receiver<bool>,
) -> String {
    if !*stderr_done.borrow() {
        let _ = tokio::time::timeout(STDERR_DRAIN_WAIT, stderr_done.wait_for(|done| *done)).await;
    }
    stderr_tail
        .lock()
        .map(|tail| tail.summary())
        .unwrap_or_default()
}

async fn inspect_exit_status(child: &Arc<Mutex<Option<ManagedChild>>>) -> Option<ExitStatus> {
    for attempt in 0..EXIT_STATUS_POLL_ATTEMPTS {
        if let Ok(mut guard) = child.try_lock() {
            let process = guard.as_mut()?;
            match process.try_wait() {
                Ok(Some(status)) => return Some(status),
                Ok(None) => {}
                Err(_) => return None,
            }
        }
        if attempt + 1 < EXIT_STATUS_POLL_ATTEMPTS {
            tokio::time::sleep(EXIT_STATUS_POLL_WAIT).await;
        }
    }
    None
}

fn format_exit_status(status: ExitStatus) -> String {
    if let Some(code) = status.code() {
        return format!("exit status {code}");
    }
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            return format!("signal {signal}");
        }
    }
    status.to_string()
}

fn format_eof_diagnostic(name: &str, status: Option<ExitStatus>, stderr: &str) -> String {
    let base = match status {
        Some(status) => format!(
            "LSP server `{name}` exited ({})",
            format_exit_status(status)
        ),
        None => format!("LSP server `{name}` closed stdio unexpectedly (EOF)"),
    };
    if stderr.is_empty() {
        base
    } else {
        format!("{base}: {stderr}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn oversized_json_never_reaches_or_closes_the_writer() {
        let (writer, mut writes) = mpsc::channel::<WriteRequest>(1);
        let (_inbound, inbox) = mpsc::channel(1);
        let transport = StdioTransport {
            server_name: "test".into(),
            writer,
            inbox: Mutex::new(inbox),
            child: Arc::new(Mutex::new(None)),
            alive: Arc::new(AtomicBool::new(true)),
        };
        // The original text fits, but JSON escaping doubles each newline.
        let oversized = serde_json::json!({"text": "\n".repeat(9 * 1024 * 1024)});
        assert!(matches!(
            transport.send(oversized).await,
            Err(LspError::MessageTooLarge { .. })
        ));
        assert!(matches!(
            writes.try_recv(),
            Err(mpsc::error::TryRecvError::Empty)
        ));
        assert!(transport.is_alive());

        let writer = tokio::spawn(async move {
            let frame = writes.recv().await.unwrap();
            assert_eq!(frame.body, Bytes::from_static(b"{\"text\":\"ok\"}"));
            frame.completion.send(Ok(())).unwrap();
        });
        transport
            .send(serde_json::json!({"text": "ok"}))
            .await
            .unwrap();
        writer.await.unwrap();
    }

    #[test]
    fn stderr_tail_bounds_lines_and_bytes() {
        let mut tail = StderrTail::default();
        for index in 0..32 {
            tail.push(&format!("line-{index:02}: {}", "中".repeat(200)));
        }
        let summary = tail.summary();
        assert!(tail.lines.len() <= MAX_STDERR_LINES);
        assert!(tail.bytes <= MAX_STDERR_BYTES);
        assert!(summary.contains("line-31"));
        assert!(!summary.contains("line-00"));
    }

    #[tokio::test]
    async fn stderr_drains_long_lines_and_keeps_logging_after_invalid_utf8() {
        let mut bytes = vec![b'x'; MAX_STDERR_LINE_BYTES * 128];
        bytes.extend_from_slice(b"\xffafter-invalid\nlast line");
        let tail = Arc::new(StdMutex::new(StderrTail::default()));
        let (done_tx, mut done_rx) = watch::channel(false);
        spawn_stderr_reader(
            "test".into(),
            std::io::Cursor::new(bytes),
            Arc::clone(&tail),
            done_tx,
        );
        tokio::time::timeout(Duration::from_secs(5), done_rx.wait_for(|done| *done))
            .await
            .unwrap()
            .unwrap();

        let tail = tail.lock().unwrap();
        assert!(tail.bytes <= MAX_STDERR_BYTES);
        assert!(
            tail.lines
                .iter()
                .any(|line| line.len() == MAX_STDERR_LINE_BYTES)
        );
        assert!(
            tail.lines
                .iter()
                .all(|line| line.len() <= MAX_STDERR_LINE_BYTES)
        );
        assert!(tail.summary().ends_with("�after-invalid | last line"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn eof_reports_exit_status_and_stderr_tail() {
        let sandbox = SandboxPolicy {
            disabled: true,
            ..Default::default()
        };
        let args = vec![
            "-c".into(),
            "printf 'first error\\nmissing binary\\n' >&2; exit 42".into(),
        ];
        let transport = StdioTransport::spawn(
            "typescript",
            "/bin/sh",
            &args,
            &HashMap::new(),
            None,
            &sandbox,
        )
        .await
        .unwrap();
        let error = transport.recv().await.unwrap_err().to_string();
        assert!(error.contains("typescript"), "{error}");
        assert!(error.contains("42"), "{error}");
        assert!(error.contains("missing binary"), "{error}");
        assert!(!transport.is_alive());
        transport.close().await.unwrap();
    }
}
