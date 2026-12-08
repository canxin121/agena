//! Ephemeral per-command local IPC bridge exposing the active session's tools
//! to `agena tool ...` inside `shell.exec`.
//!
//! Security & isolation invariants:
//! - Authenticates with an opaque per-invocation random token (`AGENA_TOOL_TOKEN`)
//!   that maps server-side to `(session_id, call_id, cancel)`; callers can never
//!   supply or forge a session ID.
//! - Uses a private Unix domain socket (or Windows named pipe) in an
//!   `agena-sandbox-tool-bridge-*` temporary directory, mounted read-only into
//!   MXC without opening host loopback or outbound network access.
//! - The token and socket are revoked immediately when `shell.exec` finishes,
//!   times out, or is cancelled.
//! - Runs nested calls through the host's live permission, hook, and approval
//!   pipeline while sharing the parent call's `permission_wait` clock so
//!   interactive approval review pauses the outer shell timeout.

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    ffi::OsString,
    io::{self, Read, Write},
    path::PathBuf,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use futures_util::future::BoxFuture;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::Semaphore,
    task::JoinSet,
};
use tokio_util::sync::CancellationToken;

use crate::tool::ToolError;

/// Environment variable holding the local IPC socket / named pipe path.
pub const SOCKET_ENV: &str = "AGENA_TOOL_SOCKET";
/// Environment variable holding the per-invocation opaque capability token.
pub const TOKEN_ENV: &str = "AGENA_TOOL_TOKEN";

const TOKEN_BYTES: usize = 32;
const MAX_FRAME_BYTES: usize = 8 * 1024 * 1024;
const MAX_CONCURRENT_REQUESTS: usize = 8;
const MAX_TOTAL_CALLS: usize = 100;
const MAX_TOTAL_METADATA_REQUESTS: usize = 400;
const MAX_RECEIPT_BYTES: usize = 16 * 1024;
const MAX_RECEIPT_NAME_BYTES: usize = 256;
const MAX_RECEIPT_CODE_BYTES: usize = 128;
const RESPONSE_WRITE_TIMEOUT: Duration = Duration::from_secs(5);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const CALL_MCP_APP_TOOL: &str = agena_domain::mcp_app_tools::CALL_MCP_APP_TOOL;

/// Exit codes shared by bridge-mode and server-mode `agena tool` invocations.
pub const EXIT_OK: i32 = 0;
/// Exit code returned by `agena tool` when a bridged tool call fails during execution.
pub const EXIT_FAILED: i32 = 1;
/// Exit code returned by `agena tool` when CLI flags or JSON input are invalid.
pub const EXIT_INVALID_INPUT: i32 = 2;
/// Exit code returned by `agena tool` when permission policy denies the bridged call.
pub const EXIT_DENIED: i32 = 3;
/// Exit code returned by `agena tool` when the requested tool is unsupported over the shell bridge.
pub const EXIT_UNSUPPORTED: i32 = 4;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
/// Wire request sent from the `agena tool` CLI subprocess to the in-process bridge server.
pub enum BridgeRequest {
    Plugins,
    List {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        plugin: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        search: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<usize>,
    },
    Help {
        tools: Vec<String>,
    },
    Call {
        tool: String,
        #[serde(default)]
        input: Value,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
/// Wire response returned by the bridge server to the `agena tool` CLI subprocess.
pub enum BridgeResponse {
    Plugins {
        plugins: Vec<BridgePluginInfo>,
    },
    Tools {
        tools: Vec<BridgeToolSummary>,
        truncated: bool,
    },
    Help {
        tools: Vec<BridgeToolDetail>,
    },
    CallResult(BridgeCallOutput),
    Error(BridgeError),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Plugin summary returned by `agena tool plugins`.
pub struct BridgePluginInfo {
    pub id: String,
    pub version: String,
    pub summary: String,
    pub tool_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Concise tool summary returned by `agena tool list`.
pub struct BridgeToolSummary {
    pub name: String,
    pub canonical_name: String,
    pub plugin_id: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Detailed tool schema and usage metadata returned by `agena tool help`.
pub struct BridgeToolDetail {
    pub name: String,
    pub canonical_name: String,
    pub plugin_id: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub help: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    pub input_schema: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_schema: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Structured result payload returned by a bridged tool invocation.
pub struct BridgeCallOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    pub text: String,
    pub truncated: bool,
    pub attachment_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Category of a shell tool bridge error, mapping directly to CLI exit codes.
pub enum BridgeErrorKind {
    InvalidInput,
    Denied,
    Unsupported,
    Failed,
}

impl BridgeErrorKind {
    /// Maps this error kind to its corresponding `agena tool` process exit code.
    pub fn exit_code(self) -> i32 {
        match self {
            Self::InvalidInput => EXIT_INVALID_INPUT,
            Self::Denied => EXIT_DENIED,
            Self::Unsupported => EXIT_UNSUPPORTED,
            Self::Failed => EXIT_FAILED,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Structured error returned over the shell tool bridge protocol.
pub struct BridgeError {
    pub code: String,
    pub kind: BridgeErrorKind,
    pub message: String,
}

impl BridgeError {
    /// Creates an `InvalidInput` bridge error.
    pub fn invalid_input(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            kind: BridgeErrorKind::InvalidInput,
            message: message.into(),
        }
    }

    /// Creates a `Denied` bridge error for permission-rejected invocations.
    pub fn denied(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            kind: BridgeErrorKind::Denied,
            message: message.into(),
        }
    }

    /// Creates an `Unsupported` bridge error for tools that cannot be called via the shell bridge.
    pub fn unsupported(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            kind: BridgeErrorKind::Unsupported,
            message: message.into(),
        }
    }

    /// Creates a `Failed` bridge error for runtime execution failures.
    pub fn failed(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            kind: BridgeErrorKind::Failed,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Audit receipt recording one tool invocation made through the shell bridge.
pub struct BridgeCallReceipt {
    pub name: String,
    pub status: BridgeCallStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Final execution status of a bridged tool call receipt.
pub enum BridgeCallStatus {
    Succeeded,
    Denied,
    Failed,
}

#[derive(Default)]
struct BridgeReceipts {
    calls: Vec<BridgeCallReceipt>,
    encoded_bytes: usize,
}

impl BridgeReceipts {
    fn push(&mut self, receipt: BridgeCallReceipt) {
        let bytes = serde_json::to_vec(&receipt)
            .expect("bridge receipt serializes")
            .len();
        let total = self.encoded_bytes + bytes + 1;
        if total < MAX_RECEIPT_BYTES {
            self.calls.push(receipt);
            self.encoded_bytes = total;
        }
    }
}

fn receipt_field(text: &str, limit: usize) -> String {
    text[..text.floor_char_boundary(limit)].to_owned()
}

/// Host-provided backend attached to a `ToolExecutor` for live shell calls.
pub trait ShellToolBridgeBackend: Send + Sync {
    fn handle<'a>(
        &'a self,
        request: BridgeRequest,
        cancel: CancellationToken,
    ) -> BoxFuture<'a, BridgeResponse>;
}

/// Filter deciding which registered tools can be invoked through `agena tool`
/// inside `shell.exec`.
///
/// Prevents recursive `agena.shell` deadlock against `SHELL_LAUNCH_WORKERS`
/// and keeps interactive, streamed, UI-card, agent, and background-launch tools
/// on direct model calls where they own their transcript slot.
pub fn shell_tool_bridge_can_invoke(tool: &agena_plugin_host::registry::RegisteredTool) -> bool {
    use agena_plugin_sdk::{ToolStreamingMode, ToolTag};

    let plugin = tool.plugin_full_name();
    plugin != "agena.shell"
        && plugin != "agena.inline_ui"
        && tool.canonical_name() != CALL_MCP_APP_TOOL
        && tool.definition().runtime.streaming == ToolStreamingMode::Buffered
        && !tool.effective_tags().iter().any(|tag| match tag {
            ToolTag::Interactive | ToolTag::Agent | ToolTag::Shell => true,
            ToolTag::Custom(tag) => tag == "background",
            _ => false,
        })
}

/// Additional MXC sandbox grants required so a sandboxed shell command can
/// execute `agena tool ...` and reach its private per-call bridge socket.
#[derive(Debug, Clone, Default)]
pub struct BridgeSandboxOverlay {
    pub private_dir: Option<PathBuf>,
    pub executable_path: Option<PathBuf>,
}

/// Running local IPC server scoped to a single `shell.exec` invocation.
pub struct ActiveShellToolBridge {
    #[cfg(unix)]
    _dir: tempfile::TempDir,
    #[cfg(unix)]
    private_dir: PathBuf,
    bin_dir: Option<PathBuf>,
    executable_path: Option<PathBuf>,
    socket_address: String,
    token: String,
    cancel: CancellationToken,
    server: tokio::task::JoinHandle<()>,
    receipts: Arc<Mutex<BridgeReceipts>>,
}

impl ActiveShellToolBridge {
    /// Starts a local IPC bridge listener bound to `backend` for one shell command execution.
    pub fn start(
        backend: Arc<dyn ShellToolBridgeBackend>,
        parent_cancel: Option<CancellationToken>,
        permission_key: Option<(i64, i64)>,
    ) -> Result<Self, ToolError> {
        let token = uuid::Uuid::new_v4().simple().to_string();
        let cancel = match parent_cancel {
            Some(parent) => parent.child_token(),
            None => CancellationToken::new(),
        };
        let executable_path = agena_process::sandbox::launcher_executable().ok();

        #[cfg(unix)]
        let (dir, private_dir, bin_dir, socket_address, listener) = {
            use std::os::unix::fs::PermissionsExt;

            let mut builder = tempfile::Builder::new();
            builder.prefix("agena-sandbox-tb-");
            let temp_dir = std::env::temp_dir();
            let dir = if temp_dir.as_os_str().len() > 64 && std::path::Path::new("/tmp").is_dir() {
                builder.tempdir_in("/tmp").or_else(|_| builder.tempdir())
            } else {
                builder.tempdir()
            }
            .map_err(|error| ToolError::plugin(format!("create shell tool bridge dir: {error}")))?;
            let _ = std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700));
            let socket_path = dir.path().join("t.sock");
            let listener = tokio::net::UnixListener::bind(&socket_path).map_err(|error| {
                ToolError::plugin(format!("bind shell tool bridge socket: {error}"))
            })?;
            let _ = std::fs::set_permissions(&socket_path, std::fs::Permissions::from_mode(0o600));

            let bin_dir = executable_path.as_ref().and_then(|exe| {
                let bin = dir.path().join("bin");
                std::fs::create_dir(&bin).ok()?;
                std::os::unix::fs::symlink(exe, bin.join("agena")).ok()?;
                Some(bin)
            });

            let address = socket_path
                .to_str()
                .ok_or_else(|| {
                    ToolError::plugin("shell tool bridge socket path must be UTF-8".to_owned())
                })?
                .to_owned();
            let private_dir = dir.path().to_path_buf();
            (dir, private_dir, bin_dir, address, Listener::Unix(listener))
        };

        #[cfg(windows)]
        let (bin_dir, socket_address, listener) = {
            use tokio::net::windows::named_pipe::ServerOptions;

            let name = format!(
                r"\\.\pipe\agena-tool-bridge-{}",
                uuid::Uuid::new_v4().simple()
            );
            let server = ServerOptions::new()
                .first_pipe_instance(true)
                .reject_remote_clients(true)
                .create(&name)
                .map_err(|error| {
                    ToolError::plugin(format!("bind shell tool bridge pipe: {error}"))
                })?;
            let bin_dir = executable_path
                .as_ref()
                .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf));
            (bin_dir, name.clone(), Listener::Pipe { name, server })
        };

        let receipts = Arc::new(Mutex::new(BridgeReceipts::default()));
        let server_cancel = cancel.clone();
        let server_token = token.clone();
        let server_receipts = receipts.clone();
        let server = tokio::spawn(serve(
            listener,
            backend,
            server_token,
            server_cancel,
            permission_key,
            server_receipts,
        ));

        Ok(Self {
            #[cfg(unix)]
            _dir: dir,
            #[cfg(unix)]
            private_dir,
            bin_dir,
            executable_path,
            socket_address,
            token,
            cancel,
            server,
            receipts,
        })
    }

    /// Inject bridge environment variables and prepend `agena` to `PATH`.
    /// Must be called after `command.before` hooks so plugin hooks cannot log
    /// or modify the ephemeral capability token.
    pub fn apply_env(&self, env: &mut HashMap<String, String>) {
        env.insert(SOCKET_ENV.to_owned(), self.socket_address.clone());
        env.insert(TOKEN_ENV.to_owned(), self.token.clone());
        if let Some(bin_dir) = &self.bin_dir {
            let entry = bin_dir.to_string_lossy();
            let path_key = env
                .keys()
                .find(|key| key.eq_ignore_ascii_case("PATH"))
                .cloned()
                .unwrap_or_else(|| "PATH".to_owned());
            let sep = if cfg!(windows) { ';' } else { ':' };
            let updated = match env.get(&path_key) {
                Some(existing) if !existing.is_empty() => format!("{entry}{sep}{existing}"),
                _ => entry.into_owned(),
            };
            env.insert(path_key, updated);
        }
    }

    /// Returns the OS sandbox path/network overlay required for child processes to reach this bridge.
    pub fn sandbox_overlay(&self) -> BridgeSandboxOverlay {
        BridgeSandboxOverlay {
            #[cfg(unix)]
            private_dir: Some(self.private_dir.clone()),
            #[cfg(not(unix))]
            private_dir: None,
            executable_path: self.executable_path.clone(),
        }
    }

    /// Stop accepting connections, cancel any in-flight nested tool calls, and
    /// return the recorded call receipts.
    pub fn shutdown_and_receipts(self) -> Vec<BridgeCallReceipt> {
        self.cancel.cancel();
        self.server.abort();

        std::mem::take(&mut self.receipts.lock().calls)
    }
}

impl Drop for ActiveShellToolBridge {
    fn drop(&mut self) {
        self.cancel.cancel();
        self.server.abort();
    }
}

enum Listener {
    #[cfg(unix)]
    Unix(tokio::net::UnixListener),
    #[cfg(windows)]
    Pipe {
        name: String,
        server: tokio::net::windows::named_pipe::NamedPipeServer,
    },
}

enum Stream {
    #[cfg(unix)]
    Unix(tokio::net::UnixStream),
    #[cfg(windows)]
    Pipe(tokio::net::windows::named_pipe::NamedPipeServer),
}

impl Listener {
    async fn accept(&mut self) -> io::Result<Stream> {
        match self {
            #[cfg(unix)]
            Self::Unix(listener) => Ok(Stream::Unix(listener.accept().await?.0)),
            #[cfg(windows)]
            Self::Pipe { name, server } => {
                use tokio::net::windows::named_pipe::ServerOptions;
                server.connect().await?;
                let next = ServerOptions::new()
                    .reject_remote_clients(true)
                    .create(name)?;
                Ok(Stream::Pipe(std::mem::replace(server, next)))
            }
        }
    }
}

struct BridgeRequestCounters {
    calls: AtomicUsize,
    metadata: AtomicUsize,
}

impl BridgeRequestCounters {
    fn new() -> Self {
        Self {
            calls: AtomicUsize::new(0),
            metadata: AtomicUsize::new(0),
        }
    }
}

async fn serve(
    mut listener: Listener,
    backend: Arc<dyn ShellToolBridgeBackend>,
    token: String,
    cancel: CancellationToken,
    permission_key: Option<(i64, i64)>,
    receipts: Arc<Mutex<BridgeReceipts>>,
) {
    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS));
    let counters = Arc::new(BridgeRequestCounters::new());
    let mut connections = JoinSet::new();

    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                connections.abort_all();
                return;
            }
            _ = connections.join_next(), if !connections.is_empty() => {}
            accepted = async {
                let permit = semaphore.clone().acquire_owned().await.expect("bridge semaphore is never closed");
                listener.accept().await.map(|stream| (stream, permit))
            } => {
                let (stream, permit) = match accepted {
                    Ok(accepted) => accepted,
                    Err(error) => {
                        tracing::debug!(%error, "shell tool bridge accept error");
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        continue;
                    }
                };
                let backend = backend.clone();
                let token = token.clone();
                let cancel = cancel.child_token();
                let counters = counters.clone();
                let receipts = receipts.clone();
                connections.spawn(async move {
                    let fut = async move {
                        let _permit = permit;
                        match stream {
                            #[cfg(unix)]
                            Stream::Unix(socket) => {
                                handle_connection(socket, &backend, &token, cancel, &counters, &receipts).await;
                            }
                            #[cfg(windows)]
                            Stream::Pipe(pipe) => {
                                handle_connection(pipe, &backend, &token, cancel, &counters, &receipts).await;
                            }
                        }
                    };
                    agena_async::permission_wait::scope(permission_key, fut).await;
                });
            }
        }
    }
}

async fn handle_connection<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    backend: &Arc<dyn ShellToolBridgeBackend>,
    expected_token: &str,
    cancel: CancellationToken,
    counters: &BridgeRequestCounters,
    receipts: &Mutex<BridgeReceipts>,
) {
    let mut received_token = [0u8; TOKEN_BYTES];
    let handshake = tokio::select! {
        biased;
        _ = cancel.cancelled() => return,
        res = tokio::time::timeout(HANDSHAKE_TIMEOUT, stream.read_exact(&mut received_token)) => res,
    };
    if !matches!(handshake, Ok(Ok(_)))
        || !constant_time_eq(&received_token, expected_token.as_bytes())
    {
        return;
    }

    let request = match tokio::select! {
        biased;
        _ = cancel.cancelled() => return,
        res = tokio::time::timeout(HANDSHAKE_TIMEOUT, read_frame_async(&mut stream)) => res,
    } {
        Ok(Ok(bytes)) => match serde_json::from_slice::<BridgeRequest>(&bytes) {
            Ok(request) => request,
            Err(error) => {
                let _ = write_response_async(
                    &mut stream,
                    &cancel,
                    &BridgeResponse::Error(BridgeError::invalid_input(
                        "tool_bridge.invalid_request",
                        format!("Invalid bridge request: {error}"),
                    )),
                )
                .await;
                return;
            }
        },
        _ => return,
    };

    let is_call = matches!(&request, BridgeRequest::Call { .. });
    let (count, limit, kind_label) = if is_call {
        (
            counters.calls.fetch_add(1, Ordering::AcqRel),
            MAX_TOTAL_CALLS,
            "calls",
        )
    } else {
        (
            counters.metadata.fetch_add(1, Ordering::AcqRel),
            MAX_TOTAL_METADATA_REQUESTS,
            "metadata queries",
        )
    };
    if count >= limit {
        let _ = write_response_async(
            &mut stream, &cancel,
            &BridgeResponse::Error(BridgeError::failed(
                "tool_bridge.request_limit",
                format!(
                    "Reached the limit of {limit} `agena tool` {kind_label} within one shell command."
                ),
            )),
        )
        .await;
        return;
    }

    let call_name = match &request {
        BridgeRequest::Call { tool, .. } => Some(receipt_field(tool, MAX_RECEIPT_NAME_BYTES)),
        _ => None,
    };

    let response = tokio::select! {
        biased;
        _ = cancel.cancelled() => BridgeResponse::Error(BridgeError::failed(
            "tool_bridge.cancelled",
            "The parent shell command was cancelled.",
        )),
        response = backend.handle(request, cancel.clone()) => response,
    };

    if let Some(name) = call_name {
        let receipt = match &response {
            BridgeResponse::CallResult(_) => BridgeCallReceipt {
                name,
                status: BridgeCallStatus::Succeeded,
                error_code: None,
            },
            BridgeResponse::Error(err) => BridgeCallReceipt {
                name,
                status: if err.kind == BridgeErrorKind::Denied {
                    BridgeCallStatus::Denied
                } else {
                    BridgeCallStatus::Failed
                },
                error_code: Some(receipt_field(&err.code, MAX_RECEIPT_CODE_BYTES)),
            },
            _ => BridgeCallReceipt {
                name,
                status: BridgeCallStatus::Failed,
                error_code: Some("tool_bridge.unexpected_response".to_owned()),
            },
        };
        receipts.lock().push(receipt);
    }

    let _ = write_response_async(&mut stream, &cancel, &response).await;
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn read_frame_async<R: AsyncRead + Unpin>(reader: &mut R) -> io::Result<Vec<u8>> {
    let len = reader.read_u32().await? as usize;
    if len > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bridge frame exceeds size limit",
        ));
    }
    let mut buf = vec![0u8; len];
    reader.read_exact(&mut buf).await?;
    Ok(buf)
}

struct FrameBuffer(Vec<u8>);

impl Write for FrameBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_FRAME_BYTES.saturating_sub(self.0.len()) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "bridge frame exceeds size limit",
            ));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn encode_frame(value: &impl Serialize) -> io::Result<Vec<u8>> {
    let mut frame = FrameBuffer(Vec::new());
    serde_json::to_writer(&mut frame, value).map_err(io::Error::other)?;
    Ok(frame.0)
}

async fn write_response_async<W: AsyncWrite + Unpin>(
    writer: &mut W,
    cancel: &CancellationToken,
    response: &BridgeResponse,
) -> io::Result<()> {
    let write = async {
        let bytes = encode_frame(response).or_else(|_| {
            encode_frame(&BridgeResponse::Error(BridgeError::failed(
                "tool_bridge.response_too_large",
                "Tool response exceeded the bridge frame limit.",
            )))
        })?;
        writer.write_u32(bytes.len() as u32).await?;
        writer.write_all(&bytes).await?;
        writer.flush().await
    };
    tokio::select! {
        biased;
        _ = cancel.cancelled() => Err(io::Error::new(io::ErrorKind::Interrupted, "shell bridge cancelled")),
        result = tokio::time::timeout(RESPONSE_WRITE_TIMEOUT, write) => {
            result.map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "bridge response write timed out"))?
        }
    }
}

// ---------------------------------------------------------------------------
// Fast-path synchronous CLI client (`agena tool ...` inside `shell.exec`)
// ---------------------------------------------------------------------------

/// Intercept `agena tool ...` before configuration or storage bootstrap when
/// running inside a `shell.exec` command with an active bridge environment.
///
/// Falls back to `None` (normal CLI dispatch) when:
/// - argv[1] is not `"tool"`
/// - `AGENA_TOOL_SOCKET` / `AGENA_TOOL_TOKEN` are absent
/// - the caller explicitly targets an external server/session/workspace via
///   `--server`, `--server-token`, `--server-password`, `--session`, or `--workspace`.
pub fn try_run_cli() -> Option<i32> {
    let args: Vec<OsString> = std::env::args_os().collect();
    if args.get(1).and_then(|s| s.to_str()) != Some("tool") {
        return None;
    }
    let socket = std::env::var(SOCKET_ENV).ok().filter(|s| !s.is_empty())?;
    let token = std::env::var(TOKEN_ENV).ok().filter(|s| !s.is_empty())?;

    let str_args: Vec<String> = args[2..]
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    if explicitly_targets_server(&str_args) {
        return None;
    }
    Some(run_bridge_cli(&socket, &token, &str_args))
}

fn explicitly_targets_server(args: &[String]) -> bool {
    // A transport option belongs to the wrapper before a tool identifier.
    // After that point the selected tool owns the tokens and their values.
    let mut args = args.iter().peekable();
    if args.peek().is_some_and(|arg| arg.as_str() == "call") {
        args.next();
    }
    while let Some(arg) = args.next() {
        let (flag, inline) = arg
            .split_once('=')
            .map_or((arg.as_str(), false), |(key, _)| (key, true));
        match flag {
            "--server" | "--server-token" | "--server-password" | "--session" | "--workspace"
            | "--data-dir" => return true,
            "--input" | "-i" | "--input-file" | "-f" if !inline => {
                args.next();
            }
            "--input" | "--input-file" | "--json" | "--envelope" | "--text" => {}
            _ => break,
        }
    }
    false
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Output formatting mode for `agena tool` call results (`Default`, `Json`, `Envelope`, `Text`).
pub enum CallOutputFormat {
    Default,
    Json,
    Text,
    Envelope,
}

/// Prints CLI usage instructions for `agena tool call` to stdout.
pub fn print_call_usage() {
    println!(
        "\
Usage:
  agena tool <tool> [--<field> <value>...] [--envelope | --text | --json]
  agena tool call [--envelope | --text | --json] <tool> [--<field> <value>...] [json-args | -]
  agena tool <tool> --help

Notes:
  - Both kebab-case (`--file-path`) and snake_case (`--file_path`) flags match schema properties.
  - Booleans accept `--flag`, `--no-flag`, or `--flag=true|false`; arrays accept repeated `--flag a --flag b` or a JSON array.
  - Pass `--envelope`, `--text`, or `--json` before `<tool>` (after `call`) if the tool itself defines a field with that name, or separate tool flags with `--`.
  - Raw JSON objects (`'{{...}}'`), `--input`, `--input-file`, and `-` (stdin) remain supported and can be combined with `--<field>` overrides."
    );
}

fn print_bridge_help() {
    println!(
        "\
Invoke tools in the current Agena session.

Usage:
  agena tool plugins [--json]
  agena tool list [plugin] [--plugin <id>] [--search <query>] [--limit <n>] [--json]
  agena tool help <tool>... [--json]
  agena tool <tool> [--<field> <value>...] [--help]
  agena tool call [--envelope | --text | --json] <tool> [--<field> <value>...] [json-args | -] [--input <json>] [--input-file <path|->]

Notes:
  - Prefer native `--<field> <value>` flags for simple arguments and shell variables (zero JSON escaping); pass `-` or `--input-file -` for stdin JSON.
  - Run `agena tool <tool> --help` (or `agena tool help <tool>...`) to see a tool's flags and compact signatures.
  - Default output prints the structured JSON payload (or text if none) for piping to `jq`/`python3`.
  - Exit codes: 0 ok, 1 execution error, 2 invalid input/unknown tool, 3 permission denied, 4 unsupported in shell."
    );
}

fn run_bridge_cli(socket: &str, token: &str, args: &[String]) -> i32 {
    if args.is_empty() || matches!(args[0].as_str(), "-h" | "--help" | "help-cli") {
        print_bridge_help();
        return EXIT_OK;
    }

    match args[0].as_str() {
        "plugins" => {
            let mut json_mode = false;
            for arg in &args[1..] {
                match arg.as_str() {
                    "--json" => json_mode = true,
                    "-h" | "--help" => {
                        println!("Usage: agena tool plugins [--json]");
                        return EXIT_OK;
                    }
                    other => {
                        eprintln!("Error: unknown option `{other}` for `agena tool plugins`");
                        return EXIT_INVALID_INPUT;
                    }
                }
            }
            match send_bridge_request(socket, token, &BridgeRequest::Plugins) {
                Ok(BridgeResponse::Plugins { plugins }) => {
                    print_plugins(&plugins, json_mode);
                    EXIT_OK
                }
                Ok(BridgeResponse::Error(err)) => print_bridge_error(&err, json_mode),
                Ok(_) => {
                    eprintln!("Error: unexpected bridge response");
                    EXIT_FAILED
                }
                Err(err) => {
                    eprintln!("Error: {err}");
                    EXIT_FAILED
                }
            }
        }
        "list" => {
            let mut plugin: Option<String> = None;
            let mut search: Option<String> = None;
            let mut limit: Option<usize> = None;
            let mut json_mode = false;
            let mut idx = 1;
            while idx < args.len() {
                match args[idx].as_str() {
                    "-h" | "--help" => {
                        println!(
                            "Usage: agena tool list [plugin] [--plugin <id>] [--search <query>] [--limit <n>] [--json]"
                        );
                        return EXIT_OK;
                    }
                    "--json" => json_mode = true,
                    "--plugin" => {
                        idx += 1;
                        let Some(val) = args.get(idx) else {
                            eprintln!("Error: --plugin requires a value");
                            return EXIT_INVALID_INPUT;
                        };
                        plugin = Some(val.clone());
                    }
                    "--search" | "-s" => {
                        idx += 1;
                        let Some(val) = args.get(idx) else {
                            eprintln!("Error: --search requires a value");
                            return EXIT_INVALID_INPUT;
                        };
                        search = Some(val.clone());
                    }
                    "--limit" | "-n" => {
                        idx += 1;
                        let Some(val) = args.get(idx) else {
                            eprintln!("Error: --limit requires a value");
                            return EXIT_INVALID_INPUT;
                        };
                        match val.parse::<usize>() {
                            Ok(n) if n > 0 => limit = Some(n),
                            _ => {
                                eprintln!("Error: --limit must be a positive integer");
                                return EXIT_INVALID_INPUT;
                            }
                        }
                    }
                    other if other.starts_with("--plugin=") => {
                        plugin = Some(other["--plugin=".len()..].to_owned());
                    }
                    other if other.starts_with("--search=") => {
                        search = Some(other["--search=".len()..].to_owned());
                    }
                    other if other.starts_with("--limit=") => {
                        match other["--limit=".len()..].parse::<usize>() {
                            Ok(n) if n > 0 => limit = Some(n),
                            _ => {
                                eprintln!("Error: --limit must be a positive integer");
                                return EXIT_INVALID_INPUT;
                            }
                        }
                    }
                    other if other.starts_with('-') => {
                        eprintln!("Error: unknown option `{other}` for `agena tool list`");
                        return EXIT_INVALID_INPUT;
                    }
                    positional => {
                        if plugin.is_none() {
                            plugin = Some(positional.to_owned());
                        } else {
                            eprintln!("Error: unexpected positional argument `{positional}`");
                            return EXIT_INVALID_INPUT;
                        }
                    }
                }
                idx += 1;
            }
            match send_bridge_request(
                socket,
                token,
                &BridgeRequest::List {
                    plugin,
                    search,
                    limit,
                },
            ) {
                Ok(BridgeResponse::Tools { tools, truncated }) => {
                    print_tools(&tools, truncated, json_mode);
                    EXIT_OK
                }
                Ok(BridgeResponse::Error(err)) => print_bridge_error(&err, json_mode),
                Ok(_) => {
                    eprintln!("Error: unexpected bridge response");
                    EXIT_FAILED
                }
                Err(err) => {
                    eprintln!("Error: {err}");
                    EXIT_FAILED
                }
            }
        }
        "help" => {
            let mut tools = Vec::new();
            let mut json_mode = false;
            for arg in &args[1..] {
                match arg.as_str() {
                    "-h" | "--help" => {
                        println!("Usage: agena tool help <tool>... [--json]");
                        return EXIT_OK;
                    }
                    "--json" => json_mode = true,
                    other if other.starts_with('-') => {
                        eprintln!("Error: unknown option `{other}` for `agena tool help`");
                        return EXIT_INVALID_INPUT;
                    }
                    name => tools.push(name.to_owned()),
                }
            }
            if tools.is_empty() {
                eprintln!("Error: specify at least one tool name: `agena tool help <tool>...`");
                return EXIT_INVALID_INPUT;
            }
            match send_bridge_request(socket, token, &BridgeRequest::Help { tools }) {
                Ok(BridgeResponse::Help { tools }) => {
                    print_tool_help(&tools, json_mode);
                    EXIT_OK
                }
                Ok(BridgeResponse::Error(err)) => print_bridge_error(&err, json_mode),
                Ok(_) => {
                    eprintln!("Error: unexpected bridge response");
                    EXIT_FAILED
                }
                Err(err) => {
                    eprintln!("Error: {err}");
                    EXIT_FAILED
                }
            }
        }
        "call" => run_bridge_call(socket, token, &args[1..]),
        other
            if matches!(
                other,
                "--envelope" | "--text" | "--json" | "--input" | "-i" | "--input-file" | "-f"
            ) || other.starts_with("--input=")
                || other.starts_with("--input-file=")
                || !other.starts_with('-') =>
        {
            run_bridge_call(socket, token, args)
        }
        other => {
            eprintln!("Error: unknown option `{other}` for `agena tool` (run `agena tool --help`)");
            EXIT_INVALID_INPUT
        }
    }
}

fn run_bridge_call(socket: &str, token: &str, args: &[String]) -> i32 {
    let parsed = match parse_call_invocation(args) {
        Ok(CallParseResult::Help) => {
            print_call_usage();
            return EXIT_OK;
        }
        Ok(CallParseResult::Invocation(inv)) => inv,
        Err(message) => {
            eprintln!("Error: {message}");
            return EXIT_INVALID_INPUT;
        }
    };

    let resolved = if parsed.needs_tool_schema() {
        let detail = match send_bridge_request(
            socket,
            token,
            &BridgeRequest::Help {
                tools: vec![parsed.tool.clone()],
            },
        ) {
            Ok(BridgeResponse::Help { mut tools }) => {
                if let Some(detail) = tools.drain(..).next() {
                    detail
                } else {
                    eprintln!("Error: tool `{}` not found", parsed.tool);
                    return EXIT_INVALID_INPUT;
                }
            }
            Ok(BridgeResponse::Error(err)) => {
                let json_err = matches!(
                    parsed.format,
                    Some(CallOutputFormat::Json | CallOutputFormat::Envelope)
                );
                return print_bridge_error(&err, json_err);
            }
            Ok(_) => {
                eprintln!("Error: unexpected bridge response");
                return EXIT_FAILED;
            }
            Err(err) => {
                eprintln!("Error: {err}");
                return EXIT_FAILED;
            }
        };
        match parsed.resolve_with_schema(&detail) {
            Ok(ResolvedCall::ShowToolHelp) => {
                print_tool_help(&[detail], false);
                return EXIT_OK;
            }
            Ok(other) => other,
            Err(message) => {
                eprintln!("Error: {message}");
                return EXIT_INVALID_INPUT;
            }
        }
    } else {
        match parsed.resolve_without_schema() {
            Ok(resolved) => resolved,
            Err(message) => {
                eprintln!("Error: {message}");
                return EXIT_INVALID_INPUT;
            }
        }
    };

    let ResolvedCall::Invoke { input, format } = resolved else {
        return EXIT_OK;
    };
    let json_err = matches!(format, CallOutputFormat::Json | CallOutputFormat::Envelope);
    match send_bridge_request(
        socket,
        token,
        &BridgeRequest::Call {
            tool: parsed.tool,
            input,
        },
    ) {
        Ok(BridgeResponse::CallResult(output)) => {
            print_call_output(&output, format);
            EXIT_OK
        }
        Ok(BridgeResponse::Error(err)) => print_bridge_error(&err, json_err),
        Ok(_) => {
            eprintln!("Error: unexpected bridge response");
            EXIT_FAILED
        }
        Err(err) => {
            eprintln!("Error: {err}");
            EXIT_FAILED
        }
    }
}

/// First-stage parsed `agena tool [call] ...` invocation before consulting a
/// tool's JSON Schema. Shared by bridge mode and standalone terminal CLI.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedCallInvocation {
    pub tool: String,
    pub format: Option<CallOutputFormat>,
    pub raw_input: Option<String>,
    pub input_file: Option<String>,
    pub trailing: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Result of parsing raw `agena tool` CLI arguments before schema resolution.
pub enum CallParseResult {
    Help,
    Invocation(ParsedCallInvocation),
}

#[derive(Debug, Clone, PartialEq)]
/// Resolved `agena tool` command ready to either display help or invoke a tool.
pub enum ResolvedCall {
    ShowToolHelp,
    Invoke {
        input: Value,
        format: CallOutputFormat,
    },
}

fn set_output_format(
    slot: &mut Option<CallOutputFormat>,
    next: CallOutputFormat,
) -> Result<(), String> {
    if let Some(prev) = *slot
        && prev != next
    {
        return Err("specify at most one of --envelope, --text, or --json".to_owned());
    }
    *slot = Some(next);
    Ok(())
}

/// Parse pre-tool options (`--envelope`, `--text`, `--json`, `--input`,
/// `--input-file`) and capture `<tool>` plus all trailing tokens verbatim.
pub fn parse_call_invocation(args: &[String]) -> Result<CallParseResult, String> {
    let mut format: Option<CallOutputFormat> = None;
    let mut raw_input: Option<String> = None;
    let mut input_file: Option<String> = None;
    let mut idx = 0;

    while idx < args.len() {
        match args[idx].as_str() {
            "-h" | "--help" => return Ok(CallParseResult::Help),
            "--envelope" => set_output_format(&mut format, CallOutputFormat::Envelope)?,
            "--text" => set_output_format(&mut format, CallOutputFormat::Text)?,
            "--json" => set_output_format(&mut format, CallOutputFormat::Json)?,
            "--input" | "-i" => {
                idx += 1;
                let Some(val) = args.get(idx) else {
                    return Err("--input requires a JSON object string".to_owned());
                };
                if raw_input.is_some() {
                    return Err("--input was provided more than once".to_owned());
                }
                raw_input = Some(val.clone());
            }
            "--input-file" | "-f" => {
                idx += 1;
                let Some(val) = args.get(idx) else {
                    return Err("--input-file requires a path or `-`".to_owned());
                };
                if input_file.is_some() {
                    return Err("--input-file was provided more than once".to_owned());
                }
                input_file = Some(val.clone());
            }
            other if other.starts_with("--input=") => {
                if raw_input.is_some() {
                    return Err("--input was provided more than once".to_owned());
                }
                raw_input = Some(other["--input=".len()..].to_owned());
            }
            other if other.starts_with("--input-file=") => {
                if input_file.is_some() {
                    return Err("--input-file was provided more than once".to_owned());
                }
                input_file = Some(other["--input-file=".len()..].to_owned());
            }
            "-" => return Err("tool name must precede `-`".to_owned()),
            other if other.starts_with('-') => {
                return Err(format!("unknown option `{other}` before tool name"));
            }
            tool => {
                return Ok(CallParseResult::Invocation(ParsedCallInvocation {
                    tool: tool.to_owned(),
                    format,
                    raw_input,
                    input_file,
                    trailing: args[idx + 1..].to_vec(),
                }));
            }
        }
        idx += 1;
    }

    Err(
        "tool name is required: `agena tool <tool> [--<field> <value>...]` or `agena tool call <tool> [json-args]`"
            .to_owned(),
    )
}

impl ParsedCallInvocation {
    /// Returns `true` when trailing arguments include flags or `--help`,
    /// requiring the tool's live `input_schema` for schema-first parsing.
    pub fn needs_tool_schema(&self) -> bool {
        self.trailing
            .iter()
            .any(|token| token.len() > 1 && token.starts_with('-'))
    }

    /// Fast path when only inline JSON, stdin `-`, or pre-tool flags are given.
    pub fn resolve_without_schema(&self) -> Result<ResolvedCall, String> {
        let mut raw_input = self.raw_input.clone();
        let mut input_file = self.input_file.clone();

        for token in &self.trailing {
            if token == "-" {
                if input_file.is_some() {
                    return Err(
                        "input source (`-` / --input-file) was provided more than once".to_owned(),
                    );
                }
                input_file = Some("-".to_owned());
            } else if token.trim_start().starts_with('{') {
                if raw_input.is_some() {
                    return Err(format!("unexpected extra argument `{token}`"));
                }
                raw_input = Some(token.clone());
            } else {
                return Err(format!(
                    "unexpected positional argument `{token}`; pass arguments as `--<field> <value>` or a JSON object (run `agena tool {} --help`)",
                    self.tool
                ));
            }
        }

        let input = parse_call_input(raw_input.as_deref(), input_file.as_deref())?;
        Ok(ResolvedCall::Invoke {
            input,
            format: self.format.unwrap_or(CallOutputFormat::Default),
        })
    }

    /// Full schema-driven resolution supporting `--<field> <value>`, kebab/snake
    /// matching, booleans, repeatable arrays, `--`, `--help`, and JSON merging.
    pub fn resolve_with_schema(&self, detail: &BridgeToolDetail) -> Result<ResolvedCall, String> {
        let schema_info = extract_root_schema_info(&detail.input_schema);
        let mut format = self.format;
        let mut raw_input = self.raw_input.clone();
        let mut input_file = self.input_file.clone();
        let mut flag_values: serde_json::Map<String, Value> = serde_json::Map::new();
        let mut array_flags_seen: HashSet<String> = HashSet::new();
        let mut after_double_dash = false;

        let mut idx = 0;
        while idx < self.trailing.len() {
            let token = &self.trailing[idx];

            if !after_double_dash && token == "--" {
                after_double_dash = true;
                idx += 1;
                continue;
            }

            if !after_double_dash && matches!(token.as_str(), "-h" | "--help") {
                return Ok(ResolvedCall::ShowToolHelp);
            }

            if !after_double_dash && token == "-" {
                if input_file.is_some() {
                    return Err(
                        "input source (`-` / --input-file) was provided more than once".to_owned(),
                    );
                }
                input_file = Some("-".to_owned());
                idx += 1;
                continue;
            }

            if !after_double_dash && !token.starts_with('-') {
                if token.trim_start().starts_with('{') && raw_input.is_none() {
                    raw_input = Some(token.clone());
                    idx += 1;
                    continue;
                }
                return Err(format!(
                    "unexpected positional argument `{token}`; pass arguments as `--<field> <value>` or a JSON object (run `agena tool {} --help`)",
                    self.tool
                ));
            }

            if let Some(rest) = token.strip_prefix("--") {
                let (flag_name, inline_val) = match rest.split_once('=') {
                    Some((k, v)) => (k, Some(v)),
                    None => (rest, None),
                };
                if flag_name.is_empty() {
                    return Err("empty option `--`".to_owned());
                }

                // 1. Schema-first property match (exact, then kebab/snake normalized).
                if let Some((prop_name, prop_schema)) = schema_info.lookup(flag_name) {
                    apply_schema_flag(
                        &detail.input_schema,
                        prop_name,
                        prop_schema,
                        flag_name,
                        inline_val,
                        &self.trailing,
                        &mut idx,
                        &mut flag_values,
                        &mut array_flags_seen,
                    )?;
                    idx += 1;
                    continue;
                }

                // 2. Boolean negation `--no-<field>` / `--no_<field>`.
                if let Some(positive) = flag_name
                    .strip_prefix("no-")
                    .or_else(|| flag_name.strip_prefix("no_"))
                    && let Some((prop_name, prop_schema)) = schema_info.lookup(positive)
                    && schema_is_boolean(prop_schema, &detail.input_schema)
                {
                    if inline_val.is_some() {
                        return Err(format!("`--{flag_name}` does not take a value"));
                    }
                    flag_values.insert(prop_name.to_owned(), Value::Bool(false));
                    idx += 1;
                    continue;
                }

                // 3. Non-colliding wrapper flags before `--` remain supported.
                if !after_double_dash {
                    match flag_name {
                        "envelope" if inline_val.is_none() => {
                            set_output_format(&mut format, CallOutputFormat::Envelope)?;
                            idx += 1;
                            continue;
                        }
                        "text" if inline_val.is_none() => {
                            set_output_format(&mut format, CallOutputFormat::Text)?;
                            idx += 1;
                            continue;
                        }
                        "json" if inline_val.is_none() => {
                            set_output_format(&mut format, CallOutputFormat::Json)?;
                            idx += 1;
                            continue;
                        }
                        "input" => {
                            let val = match inline_val {
                                Some(v) => v.to_owned(),
                                None => {
                                    idx += 1;
                                    self.trailing
                                        .get(idx)
                                        .ok_or_else(|| {
                                            "--input requires a JSON object string".to_owned()
                                        })?
                                        .clone()
                                }
                            };
                            if raw_input.is_some() {
                                return Err("--input was provided more than once".to_owned());
                            }
                            raw_input = Some(val);
                            idx += 1;
                            continue;
                        }
                        "input-file" => {
                            let val = match inline_val {
                                Some(v) => v.to_owned(),
                                None => {
                                    idx += 1;
                                    self.trailing
                                        .get(idx)
                                        .ok_or_else(|| {
                                            "--input-file requires a path or `-`".to_owned()
                                        })?
                                        .clone()
                                }
                            };
                            if input_file.is_some() {
                                return Err("--input-file was provided more than once".to_owned());
                            }
                            input_file = Some(val);
                            idx += 1;
                            continue;
                        }
                        _ => {}
                    }
                }

                // 4. Open-map schemas with no named properties accept arbitrary `--key value`.
                if schema_info.properties.is_empty() && schema_info.allows_additional {
                    let val = match inline_val {
                        Some(v) => v.to_owned(),
                        None => {
                            idx += 1;
                            self.trailing
                                .get(idx)
                                .ok_or_else(|| format!("`--{flag_name}` requires a value"))?
                                .clone()
                        }
                    };
                    let coerced = coerce_open_value(&val);
                    flag_values.insert(flag_name.to_owned(), coerced);
                    idx += 1;
                    continue;
                }

                return Err(unknown_flag_error(&detail.name, flag_name, &schema_info));
            }

            if !after_double_dash && (token == "-i" || token == "-f") {
                idx += 1;
                let val = self
                    .trailing
                    .get(idx)
                    .ok_or_else(|| format!("`{token}` requires a value"))?
                    .clone();
                if token == "-i" {
                    if raw_input.is_some() {
                        return Err("--input was provided more than once".to_owned());
                    }
                    raw_input = Some(val);
                } else {
                    if input_file.is_some() {
                        return Err("--input-file was provided more than once".to_owned());
                    }
                    input_file = Some(val);
                }
                idx += 1;
                continue;
            }

            return Err(format!(
                "unknown option `{token}` for `{}` (run `agena tool {} --help`)",
                detail.name, detail.name
            ));
        }

        let mut merged = match parse_call_input(raw_input.as_deref(), input_file.as_deref())? {
            Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        for (key, value) in flag_values {
            merged.insert(key, value);
        }

        Ok(ResolvedCall::Invoke {
            input: Value::Object(merged),
            format: format.unwrap_or(CallOutputFormat::Default),
        })
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_schema_flag(
    root: &Value,
    prop_name: &str,
    prop_schema: &Value,
    flag_name: &str,
    inline_val: Option<&str>,
    tokens: &[String],
    idx: &mut usize,
    flag_values: &mut serde_json::Map<String, Value>,
    array_flags_seen: &mut HashSet<String>,
) -> Result<(), String> {
    if schema_is_boolean(prop_schema, root) {
        let bool_val = match inline_val {
            Some(v) => parse_strict_bool(v, flag_name)?,
            None => match tokens.get(*idx + 1).map(String::as_str) {
                Some("true") => {
                    *idx += 1;
                    true
                }
                Some("false") => {
                    *idx += 1;
                    false
                }
                _ => true,
            },
        };
        flag_values.insert(prop_name.to_owned(), Value::Bool(bool_val));
        return Ok(());
    }

    let raw_val = match inline_val {
        Some(v) => v,
        None => {
            *idx += 1;
            tokens
                .get(*idx)
                .map(String::as_str)
                .ok_or_else(|| format!("`--{flag_name}` requires a value"))?
        }
    };

    if let Some(item_schema) = array_item_schema(prop_schema, root) {
        let first_seen = array_flags_seen.insert(prop_name.to_owned());
        if first_seen
            && raw_val.trim_start().starts_with('[')
            && let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw_val)
        {
            flag_values.insert(prop_name.to_owned(), Value::Array(items));
            return Ok(());
        }
        let coerced = coerce_cli_value(raw_val, item_schema, root, flag_name)?;
        if first_seen {
            flag_values.insert(prop_name.to_owned(), Value::Array(vec![coerced]));
        } else if let Some(Value::Array(arr)) = flag_values.get_mut(prop_name) {
            arr.push(coerced);
        } else {
            flag_values.insert(prop_name.to_owned(), Value::Array(vec![coerced]));
        }
        return Ok(());
    }

    let coerced = coerce_cli_value(raw_val, prop_schema, root, flag_name)?;
    flag_values.insert(prop_name.to_owned(), coerced);
    Ok(())
}

struct RootSchemaInfo {
    properties: BTreeMap<String, Value>,
    required: HashSet<String>,
    allows_additional: bool,
    is_union_root: bool,
}

impl RootSchemaInfo {
    fn lookup(&self, flag_name: &str) -> Option<(&str, &Value)> {
        if let Some((k, v)) = self.properties.get_key_value(flag_name) {
            return Some((k.as_str(), v));
        }
        let target = flag_name.replace('-', "_");
        self.properties
            .iter()
            .find(|(k, _)| k.replace('-', "_") == target)
            .map(|(k, v)| (k.as_str(), v))
    }

    fn ordered_keys(&self) -> Vec<&String> {
        let mut keys: Vec<&String> = self.properties.keys().collect();
        keys.sort_by(|left, right| {
            let left_req = self.required.contains(left.as_str());
            let right_req = self.required.contains(right.as_str());
            right_req.cmp(&left_req).then_with(|| left.cmp(right))
        });
        keys
    }
}

fn resolve_ref<'a>(node: &'a Value, root: &'a Value) -> &'a Value {
    let mut current = node;
    let mut depth = 0;
    while depth < 8 {
        let Some(reference) = current
            .as_object()
            .and_then(|obj| obj.get("$ref"))
            .and_then(Value::as_str)
        else {
            break;
        };
        let Some(pointer) = reference.strip_prefix('#') else {
            break;
        };
        let Some(target) = root.pointer(pointer) else {
            break;
        };
        current = target;
        depth += 1;
    }
    current
}

fn extract_root_schema_info(root: &Value) -> RootSchemaInfo {
    let mut info = RootSchemaInfo {
        properties: BTreeMap::new(),
        required: HashSet::new(),
        allows_additional: false,
        is_union_root: false,
    };
    collect_object_schema(root, root, &mut info, true, 0);
    info
}

fn collect_object_schema(
    node: &Value,
    root: &Value,
    info: &mut RootSchemaInfo,
    propagate_required: bool,
    depth: usize,
) {
    if depth >= 6 {
        return;
    }
    let resolved = resolve_ref(node, root);
    let Some(obj) = resolved.as_object() else {
        return;
    };

    if let Some(props) = obj.get("properties").and_then(Value::as_object) {
        for (k, v) in props {
            info.properties
                .entry(k.clone())
                .and_modify(|existing| {
                    if existing != v {
                        *existing = merge_variant_schemas(existing.clone(), v.clone());
                    }
                })
                .or_insert_with(|| v.clone());
        }
    }
    if propagate_required && let Some(req) = obj.get("required").and_then(Value::as_array) {
        for name in req.iter().filter_map(Value::as_str) {
            info.required.insert(name.to_owned());
        }
    }
    match obj.get("additionalProperties") {
        Some(Value::Bool(true)) | Some(Value::Object(_)) => info.allows_additional = true,
        _ => {}
    }

    if let Some(members) = obj.get("allOf").and_then(Value::as_array) {
        for member in members {
            collect_object_schema(member, root, info, propagate_required, depth + 1);
        }
    }

    if let Some(variants) = obj
        .get("oneOf")
        .or_else(|| obj.get("anyOf"))
        .and_then(Value::as_array)
        && !variants.is_empty()
    {
        info.is_union_root = true;
        let mut common_required: Option<HashSet<String>> = None;
        for variant in variants {
            let mut sub = RootSchemaInfo {
                properties: BTreeMap::new(),
                required: HashSet::new(),
                allows_additional: false,
                is_union_root: false,
            };
            collect_object_schema(variant, root, &mut sub, true, depth + 1);
            for (k, v) in sub.properties {
                info.properties
                    .entry(k)
                    .and_modify(|existing| {
                        if existing != &v {
                            *existing = merge_variant_schemas(existing.clone(), v.clone());
                        }
                    })
                    .or_insert(v);
            }
            if sub.allows_additional {
                info.allows_additional = true;
            }
            common_required = Some(match common_required {
                None => sub.required,
                Some(prev) => prev.intersection(&sub.required).cloned().collect(),
            });
        }
        if propagate_required && let Some(common) = common_required {
            info.required.extend(common);
        }
    }
}

fn merge_variant_schemas(left: Value, right: Value) -> Value {
    let mut variants = match left {
        Value::Object(mut map)
            if map.len() == 1 && map.get("anyOf").and_then(Value::as_array).is_some() =>
        {
            match map.remove("anyOf") {
                Some(Value::Array(arr)) => arr,
                _ => Vec::new(),
            }
        }
        other => vec![other],
    };
    if !variants.contains(&right) {
        variants.push(right);
    }
    serde_json::json!({ "anyOf": variants })
}

fn schema_is_boolean(node: &Value, root: &Value) -> bool {
    let resolved = resolve_ref(node, root);
    let Some(obj) = resolved.as_object() else {
        return false;
    };
    if let Some(ty) = obj.get("type") {
        return match ty {
            Value::String(s) => s == "boolean",
            Value::Array(arr) => {
                let mut has_bool = false;
                for item in arr {
                    match item.as_str() {
                        Some("boolean") => has_bool = true,
                        Some("null") => {}
                        _ => return false,
                    }
                }
                has_bool
            }
            _ => false,
        };
    }
    if let Some(variants) = obj
        .get("oneOf")
        .or_else(|| obj.get("anyOf"))
        .and_then(Value::as_array)
    {
        let mut has_bool = false;
        for v in variants {
            let rv = resolve_ref(v, root);
            if rv.get("type").and_then(Value::as_str) == Some("null") {
                continue;
            }
            if schema_is_boolean(rv, root) {
                has_bool = true;
            } else {
                return false;
            }
        }
        return has_bool;
    }
    false
}

fn array_item_schema<'a>(node: &'a Value, root: &'a Value) -> Option<&'a Value> {
    let resolved = resolve_ref(node, root);
    let obj = resolved.as_object()?;
    let is_array = match obj.get("type") {
        Some(Value::String(s)) => s == "array",
        Some(Value::Array(arr)) => {
            arr.iter().any(|v| v.as_str() == Some("array"))
                && arr
                    .iter()
                    .all(|v| matches!(v.as_str(), Some("array" | "null")))
        }
        None => obj.contains_key("items"),
        _ => false,
    };
    if is_array {
        return Some(obj.get("items").unwrap_or(&Value::Null));
    }
    if let Some(variants) = obj
        .get("oneOf")
        .or_else(|| obj.get("anyOf"))
        .and_then(Value::as_array)
    {
        let mut found: Option<&'a Value> = None;
        for v in variants {
            let rv = resolve_ref(v, root);
            if rv.get("type").and_then(Value::as_str) == Some("null") {
                continue;
            }
            {
                let items = array_item_schema(rv, root)?;
                if found.is_some() {
                    return None;
                }
                found = Some(items);
            }
        }
        return found;
    }
    None
}

fn parse_strict_bool(raw: &str, flag_name: &str) -> Result<bool, String> {
    match raw {
        "true" => Ok(true),
        "false" => Ok(false),
        other => Err(format!(
            "invalid boolean `{other}` for `--{flag_name}` (expected `true` or `false`)"
        )),
    }
}

fn coerce_cli_value(
    raw: &str,
    schema: &Value,
    root: &Value,
    flag_name: &str,
) -> Result<Value, String> {
    let resolved = resolve_ref(schema, root);
    let Some(obj) = resolved.as_object() else {
        return Ok(Value::String(raw.to_owned()));
    };

    if let Some(const_val) = obj.get("const") {
        if const_val.as_str() == Some(raw) {
            return Ok(const_val.clone());
        }
        if let Ok(parsed) = serde_json::from_str::<Value>(raw)
            && &parsed == const_val
        {
            return Ok(parsed);
        }
        return Ok(Value::String(raw.to_owned()));
    }

    if let Some(variants) = obj.get("enum").and_then(Value::as_array)
        && !variants.is_empty()
    {
        for variant in variants {
            if variant.as_str() == Some(raw) {
                return Ok(variant.clone());
            }
        }
        if let Ok(parsed) = serde_json::from_str::<Value>(raw)
            && variants.contains(&parsed)
        {
            return Ok(parsed);
        }
        // Keep strings as string so downstream validation reports the exact enum mismatch.
        if variants.iter().all(Value::is_string) {
            return Ok(Value::String(raw.to_owned()));
        }
    }

    if let Some(variants) = obj
        .get("oneOf")
        .or_else(|| obj.get("anyOf"))
        .and_then(Value::as_array)
        && !variants.is_empty()
    {
        return coerce_union_value(raw, variants, root, flag_name);
    }

    if let Some(members) = obj.get("allOf").and_then(Value::as_array)
        && members.len() == 1
    {
        return coerce_cli_value(raw, &members[0], root, flag_name);
    }

    if let Some(ty) = obj.get("type") {
        match ty {
            Value::String(name) => return coerce_typed_value(raw, name, flag_name),
            Value::Array(types) => {
                let names: Vec<&str> = types.iter().filter_map(Value::as_str).collect();
                let nullable = names.contains(&"null");
                let non_null: Vec<&str> = names.into_iter().filter(|t| *t != "null").collect();
                if nullable && raw == "null" && !non_null.contains(&"string") {
                    return Ok(Value::Null);
                }
                if non_null.len() == 1 {
                    return coerce_typed_value(raw, non_null[0], flag_name);
                }
                for candidate in ["object", "array", "boolean", "integer", "number", "string"] {
                    if non_null.contains(&candidate)
                        && let Ok(val) = coerce_typed_value(raw, candidate, flag_name)
                    {
                        return Ok(val);
                    }
                }
            }
            _ => {}
        }
    }

    if obj.contains_key("properties") || obj.contains_key("additionalProperties") {
        return coerce_typed_value(raw, "object", flag_name);
    }
    if obj.contains_key("items") {
        return coerce_typed_value(raw, "array", flag_name);
    }

    Ok(coerce_open_value(raw))
}

fn coerce_union_value(
    raw: &str,
    variants: &[Value],
    root: &Value,
    flag_name: &str,
) -> Result<Value, String> {
    let mut accepts_string = false;
    let mut accepts_null = false;

    for variant in variants {
        let rv = resolve_ref(variant, root);
        if let Some(obj) = rv.as_object() {
            if obj.get("const").and_then(Value::as_str) == Some(raw) {
                return Ok(Value::String(raw.to_owned()));
            }
            if let Some(enums) = obj.get("enum").and_then(Value::as_array)
                && enums.iter().any(|e| e.as_str() == Some(raw))
            {
                return Ok(Value::String(raw.to_owned()));
            }
            match obj.get("type").and_then(Value::as_str) {
                Some("string") => accepts_string = true,
                Some("null") => accepts_null = true,
                Some("object") if raw.trim_start().starts_with('{') => {
                    if let Ok(val) = coerce_typed_value(raw, "object", flag_name) {
                        return Ok(val);
                    }
                }
                Some("array") if raw.trim_start().starts_with('[') => {
                    if let Ok(val) = coerce_typed_value(raw, "array", flag_name) {
                        return Ok(val);
                    }
                }
                Some("boolean") if matches!(raw, "true" | "false") => {
                    return Ok(Value::Bool(raw == "true"));
                }
                Some("integer") => {
                    if let Ok(val) = coerce_typed_value(raw, "integer", flag_name) {
                        return Ok(val);
                    }
                }
                Some("number") => {
                    if let Ok(val) = coerce_typed_value(raw, "number", flag_name) {
                        return Ok(val);
                    }
                }
                None if (obj.contains_key("properties")
                    || obj.contains_key("additionalProperties"))
                    && raw.trim_start().starts_with('{') =>
                {
                    if let Ok(val) = coerce_typed_value(raw, "object", flag_name) {
                        return Ok(val);
                    }
                }
                _ => {}
            }
        }
    }

    if accepts_string {
        return Ok(Value::String(raw.to_owned()));
    }
    if accepts_null && raw == "null" {
        return Ok(Value::Null);
    }

    let mut last_err = None;
    for variant in variants {
        let rv = resolve_ref(variant, root);
        if rv.get("type").and_then(Value::as_str) == Some("null") {
            continue;
        }
        match coerce_cli_value(raw, rv, root, flag_name) {
            Ok(val) => return Ok(val),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| format!("invalid value `{raw}` for `--{flag_name}`")))
}

fn coerce_typed_value(raw: &str, type_name: &str, flag_name: &str) -> Result<Value, String> {
    match type_name {
        "string" => Ok(Value::String(raw.to_owned())),
        "boolean" => Ok(Value::Bool(parse_strict_bool(raw, flag_name)?)),
        "integer" => {
            if let Ok(v) = raw.parse::<i64>() {
                Ok(Value::Number(v.into()))
            } else if let Ok(v) = raw.parse::<u64>() {
                Ok(Value::Number(v.into()))
            } else {
                Err(format!("invalid integer `{raw}` for `--{flag_name}`"))
            }
        }
        "number" => {
            let parsed = raw
                .parse::<f64>()
                .map_err(|_| format!("invalid number `{raw}` for `--{flag_name}`"))?;
            let num = serde_json::Number::from_f64(parsed)
                .ok_or_else(|| format!("non-finite number `{raw}` for `--{flag_name}`"))?;
            Ok(Value::Number(num))
        }
        "null" => {
            if raw == "null" {
                Ok(Value::Null)
            } else {
                Err(format!("expected `null` for `--{flag_name}`"))
            }
        }
        "object" => {
            let parsed: Value = serde_json::from_str(raw)
                .map_err(|err| format!("`--{flag_name}` expects a JSON object: {err}"))?;
            if !parsed.is_object() {
                return Err(format!("`--{flag_name}` expects a JSON object"));
            }
            Ok(parsed)
        }
        "array" => {
            let parsed: Value = serde_json::from_str(raw)
                .map_err(|err| format!("`--{flag_name}` expects a JSON array: {err}"))?;
            if !parsed.is_array() {
                return Err(format!("`--{flag_name}` expects a JSON array"));
            }
            Ok(parsed)
        }
        _ => Ok(Value::String(raw.to_owned())),
    }
}

fn coerce_open_value(raw: &str) -> Value {
    let trimmed = raw.trim();
    if (trimmed.starts_with('{') || trimmed.starts_with('['))
        && let Ok(parsed) = serde_json::from_str::<Value>(trimmed)
    {
        return parsed;
    }
    Value::String(raw.to_owned())
}

fn to_kebab_flag(prop_name: &str) -> String {
    prop_name.replace('_', "-")
}

fn unknown_flag_error(tool: &str, flag_name: &str, info: &RootSchemaInfo) -> String {
    let keys = info.ordered_keys();
    if keys.is_empty() {
        return format!(
            "unknown option `--{flag_name}` for `{tool}` (run `agena tool {tool} --help`)"
        );
    }
    let preview: Vec<String> = keys
        .iter()
        .take(10)
        .map(|k| format!("--{}", to_kebab_flag(k)))
        .collect();
    let suffix = if keys.len() > 10 {
        format!(", ... (+{} more)", keys.len() - 10)
    } else {
        String::new()
    };
    format!(
        "unknown option `--{flag_name}` for `{tool}` (available: {}{suffix}; run `agena tool {tool} --help`)",
        preview.join(", ")
    )
}

fn format_tool_usage_line(tool_name: &str, input_schema: &Value) -> String {
    let info = extract_root_schema_info(input_schema);
    let keys = info.ordered_keys();
    if keys.is_empty() {
        return format!("Usage: agena tool {tool_name}");
    }

    const MAX_USAGE_FLAGS: usize = 8;
    let mut parts = Vec::with_capacity(keys.len().min(MAX_USAGE_FLAGS) + 1);
    for key in keys.iter().take(MAX_USAGE_FLAGS) {
        let prop_schema = &info.properties[*key];
        let flag = format!("--{}", to_kebab_flag(key));
        let req = info.required.contains(key.as_str()) && !info.is_union_root;
        let is_bool = schema_is_boolean(prop_schema, input_schema);
        let placeholder = usage_type_placeholder(prop_schema, input_schema);
        let item = if is_bool && !req {
            format!("[{flag}]")
        } else if req {
            format!("{flag} {placeholder}")
        } else {
            format!("[{flag} {placeholder}]")
        };
        parts.push(item);
    }
    if keys.len() > MAX_USAGE_FLAGS {
        parts.push(format!("[... +{} more]", keys.len() - MAX_USAGE_FLAGS));
    }
    format!("Usage: agena tool {tool_name} {}", parts.join(" "))
}

fn usage_type_placeholder(schema: &Value, root: &Value) -> &'static str {
    if schema_is_boolean(schema, root) {
        return "<bool>";
    }
    if let Some(item_schema) = array_item_schema(schema, root) {
        let inner = resolve_ref(item_schema, root);
        return match inner.get("type").and_then(Value::as_str) {
            Some("integer") => "<int>...",
            Some("number") => "<num>...",
            Some("object") => "<json>...",
            _ => "<value>...",
        };
    }
    let resolved = resolve_ref(schema, root);
    let Some(obj) = resolved.as_object() else {
        return "<value>";
    };
    if obj.get("enum").and_then(Value::as_array).is_some() {
        return "<enum>";
    }
    match obj.get("type") {
        Some(Value::String(s)) => match s.as_str() {
            "string" => "<string>",
            "integer" => "<int>",
            "number" => "<num>",
            "object" => "<json>",
            _ => "<value>",
        },
        Some(Value::Array(arr)) => {
            for t in arr.iter().filter_map(Value::as_str) {
                if t != "null" {
                    return match t {
                        "string" => "<string>",
                        "integer" => "<int>",
                        "number" => "<num>",
                        "object" => "<json>",
                        _ => "<value>",
                    };
                }
            }
            "<value>"
        }
        _ if obj.contains_key("properties") || obj.contains_key("additionalProperties") => "<json>",
        _ => "<value>",
    }
}

/// Parse JSON object arguments from inline string, file path, or stdin (`-`).
pub fn parse_call_input(
    raw_input: Option<&str>,
    input_file: Option<&str>,
) -> Result<Value, String> {
    if raw_input.is_some() && input_file.is_some() {
        return Err("provide either inline JSON arguments or --input-file, not both".to_owned());
    }
    let owned;
    let text = if let Some(path) = input_file {
        owned = if path == "-" {
            read_cli_input(io::stdin().lock()).map_err(|error| format!("read stdin: {error}"))?
        } else {
            let file = std::fs::File::open(path)
                .map_err(|error| format!("open input file `{path}`: {error}"))?;
            read_cli_input(file).map_err(|error| format!("read input file `{path}`: {error}"))?
        };
        owned.as_str()
    } else if let Some(raw) = raw_input {
        if raw.len() > MAX_FRAME_BYTES {
            return Err("tool input exceeds the bridge frame limit".into());
        }
        raw
    } else {
        return Ok(Value::Object(Default::default()));
    };
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(Value::Object(Default::default()));
    }
    let value: Value =
        serde_json::from_str(trimmed).map_err(|error| format!("invalid JSON input: {error}"))?;
    if !value.is_object() {
        return Err("tool input must be a JSON object".to_owned());
    }
    Ok(value)
}

fn read_cli_input(reader: impl Read) -> io::Result<String> {
    let mut bytes = Vec::new();
    reader
        .take(MAX_FRAME_BYTES as u64 + 1)
        .read_to_end(&mut bytes)?;
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "tool input exceeds the bridge frame limit",
        ));
    }
    String::from_utf8(bytes).map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))
}

/// Formats and prints the plugin list returned by the shell tool bridge.
pub fn print_plugins(plugins: &[BridgePluginInfo], json_mode: bool) {
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(plugins).unwrap_or_else(|_| "[]".to_owned())
        );
        return;
    }
    for plugin in plugins {
        println!(
            "{}\t({} tools)\t{}",
            plugin.id, plugin.tool_count, plugin.summary
        );
    }
}

/// Formats and prints the tool summary list returned by the shell tool bridge.
pub fn print_tools(tools: &[BridgeToolSummary], truncated: bool, json_mode: bool) {
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "tools": tools,
                "truncated": truncated,
            }))
            .unwrap_or_else(|_| "{}".to_owned())
        );
        return;
    }
    for tool in tools {
        println!("{}\t[{}]\t{}", tool.name, tool.plugin_id, tool.summary);
    }
    if truncated {
        eprintln!("(truncated; narrow with --plugin or --search, or increase --limit)");
    }
}

/// Formats and prints detailed tool help and schemas returned by the shell tool bridge.
pub fn print_tool_help(tools: &[BridgeToolDetail], json_mode: bool) {
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(tools).unwrap_or_else(|_| "[]".to_owned())
        );
        return;
    }
    print!("{}", format_tool_help_text(tools));
}

/// Format compact TypeScript-style tool signatures for LLM and terminal use.
/// Use `--json` when full raw JSON Schema is needed programmatically.
pub fn format_tool_help_text(tools: &[BridgeToolDetail]) -> String {
    let mut out = String::new();
    for (idx, tool) in tools.iter().enumerate() {
        if idx > 0 {
            out.push_str("\n---\n\n");
        }
        if tool.name == tool.canonical_name {
            out.push_str(&format!("{} [{}]\n", tool.name, tool.plugin_id));
        } else {
            out.push_str(&format!(
                "{} ({}) [{}]\n",
                tool.name, tool.canonical_name, tool.plugin_id
            ));
        }
        let summary = tool.summary.trim();
        let help = tool.help.trim();
        if !summary.is_empty() {
            out.push_str(summary);
            out.push('\n');
        }
        if !help.is_empty() && help != summary {
            out.push('\n');
            out.push_str(help);
            out.push('\n');
        }
        out.push('\n');
        out.push_str(&format_tool_usage_line(&tool.name, &tool.input_schema));
        out.push('\n');
        out.push_str(&format!(
            "Input: {}\n",
            render_compact_schema(&tool.input_schema)
        ));
        if let Some(output) = &tool.output_schema
            && !output.is_null()
        {
            out.push_str(&format!("Output: {}\n", render_compact_schema(output)));
        }
    }
    out
}

const MAX_SCHEMA_DEPTH: usize = 4;
const MAX_DOC_COMMENT_CHARS: usize = 100;

/// Render a JSON Schema into a compact TypeScript-like type expression.
pub fn render_compact_schema(schema: &Value) -> String {
    let mut visiting = HashSet::new();
    render_schema_node(schema, schema, 0, &mut visiting)
}

fn render_schema_node(
    node: &Value,
    root: &Value,
    indent: usize,
    visiting: &mut HashSet<String>,
) -> String {
    if let Some(boolean) = node.as_bool() {
        return if boolean { "unknown" } else { "never" }.to_owned();
    }
    let Some(obj) = node.as_object() else {
        return "unknown".to_owned();
    };

    if let Some(reference) = obj.get("$ref").and_then(Value::as_str) {
        if let Some(pointer) = reference.strip_prefix('#') {
            let short_name = pointer.rsplit('/').next().unwrap_or("unknown");
            if !visiting.insert(reference.to_owned()) {
                return short_name.to_owned();
            }
            let rendered = root
                .pointer(pointer)
                .map(|target| render_schema_node(target, root, indent, visiting))
                .unwrap_or_else(|| short_name.to_owned());
            visiting.remove(reference);
            return rendered;
        }
        return "unknown".to_owned();
    }

    if let Some(const_val) = obj.get("const") {
        return serde_json::to_string(const_val).unwrap_or_else(|_| "unknown".to_owned());
    }

    if let Some(variants) = obj.get("enum").and_then(Value::as_array)
        && !variants.is_empty()
    {
        return variants
            .iter()
            .filter_map(|v| serde_json::to_string(v).ok())
            .collect::<Vec<_>>()
            .join(" | ");
    }

    if let Some(variants) = obj
        .get("oneOf")
        .or_else(|| obj.get("anyOf"))
        .and_then(Value::as_array)
        && !variants.is_empty()
    {
        let mut parts = Vec::with_capacity(variants.len());
        for variant in variants {
            let rendered = render_schema_node(variant, root, indent, visiting);
            if !parts.contains(&rendered) {
                parts.push(rendered);
            }
        }
        return parts.join(" | ");
    }

    if let Some(members) = obj.get("allOf").and_then(Value::as_array)
        && !members.is_empty()
    {
        let mut parts = Vec::with_capacity(members.len());
        for member in members {
            let rendered = render_schema_node(member, root, indent, visiting);
            if !parts.contains(&rendered) {
                parts.push(rendered);
            }
        }
        return parts.join(" & ");
    }

    if let Some(ty) = obj.get("type") {
        match ty {
            Value::String(name) => {
                return render_typed_node(name, obj, root, indent, visiting);
            }
            Value::Array(types) => {
                let mut nullable = false;
                let mut parts = Vec::new();
                for item in types {
                    let Some(name) = item.as_str() else {
                        continue;
                    };
                    if name == "null" {
                        nullable = true;
                        continue;
                    }
                    let rendered = render_typed_node(name, obj, root, indent, visiting);
                    if !parts.contains(&rendered) {
                        parts.push(rendered);
                    }
                }
                if nullable {
                    parts.push("null".to_owned());
                }
                if !parts.is_empty() {
                    return parts.join(" | ");
                }
            }
            _ => {}
        }
    }

    if obj.contains_key("properties") || obj.contains_key("additionalProperties") {
        return render_object_node(obj, root, indent, visiting);
    }
    if obj.contains_key("items") {
        return render_array_node(obj, root, indent, visiting);
    }

    "unknown".to_owned()
}

fn render_typed_node(
    type_name: &str,
    obj: &serde_json::Map<String, Value>,
    root: &Value,
    indent: usize,
    visiting: &mut HashSet<String>,
) -> String {
    match type_name {
        "object" => render_object_node(obj, root, indent, visiting),
        "array" => render_array_node(obj, root, indent, visiting),
        "string" | "integer" | "number" | "boolean" | "null" => type_name.to_owned(),
        other => other.to_owned(),
    }
}

fn render_array_node(
    obj: &serde_json::Map<String, Value>,
    root: &Value,
    indent: usize,
    visiting: &mut HashSet<String>,
) -> String {
    let Some(items) = obj.get("items") else {
        return "unknown[]".to_owned();
    };
    let elem = render_schema_node(items, root, indent, visiting);
    if (elem.contains(" | ") || elem.contains(" & "))
        && !elem.starts_with('{')
        && !elem.starts_with('(')
    {
        format!("({elem})[]")
    } else {
        format!("{elem}[]")
    }
}

fn render_object_node(
    obj: &serde_json::Map<String, Value>,
    root: &Value,
    indent: usize,
    visiting: &mut HashSet<String>,
) -> String {
    let props = obj.get("properties").and_then(Value::as_object);
    let has_props = props.is_some_and(|map| !map.is_empty());

    if !has_props {
        return match obj.get("additionalProperties") {
            Some(Value::Bool(true)) => "Record<string, unknown>".to_owned(),
            Some(schema @ Value::Object(_)) => {
                let value_ty = render_schema_node(schema, root, indent, visiting);
                format!("Record<string, {value_ty}>")
            }
            _ => "{}".to_owned(),
        };
    }

    if indent >= MAX_SCHEMA_DEPTH {
        return "{ ... }".to_owned();
    }

    let props = props.expect("checked non-empty");
    let required: HashSet<&str> = obj
        .get("required")
        .and_then(Value::as_array)
        .map(|arr| arr.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();

    // Put required properties first so callers immediately see mandatory fields.
    let mut keys: Vec<&String> = props.keys().collect();
    keys.sort_by(|left, right| {
        let left_req = required.contains(left.as_str());
        let right_req = required.contains(right.as_str());
        right_req.cmp(&left_req).then_with(|| left.cmp(right))
    });

    let pad = "  ".repeat(indent + 1);
    let close_pad = "  ".repeat(indent);
    let mut lines = Vec::with_capacity(keys.len() + 1);
    for key in keys {
        let field_schema = &props[key];
        let opt = if required.contains(key.as_str()) {
            ""
        } else {
            "?"
        };
        let ty = render_schema_node(field_schema, root, indent + 1, visiting);
        let key_repr = format_ts_property_key(key);
        let doc = if indent <= 1 {
            short_doc_comment(field_schema)
        } else {
            None
        };
        match doc {
            Some(comment) if !ty.contains('\n') => {
                lines.push(format!("{pad}{key_repr}{opt}: {ty}; // {comment}"));
            }
            Some(comment) => {
                lines.push(format!("{pad}// {comment}"));
                lines.push(format!("{pad}{key_repr}{opt}: {ty};"));
            }
            None => {
                lines.push(format!("{pad}{key_repr}{opt}: {ty};"));
            }
        }
    }

    if let Some(extra @ Value::Object(_)) = obj.get("additionalProperties") {
        let value_ty = render_schema_node(extra, root, indent + 1, visiting);
        lines.push(format!("{pad}[key: string]: {value_ty};"));
    }

    format!("{{\n{}\n{close_pad}}}", lines.join("\n"))
}

fn format_ts_property_key(key: &str) -> String {
    let mut chars = key.chars();
    let valid_ident = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
    if valid_ident {
        key.to_owned()
    } else {
        serde_json::to_string(key).unwrap_or_else(|_| format!("\"{key}\""))
    }
}

fn short_doc_comment(schema: &Value) -> Option<String> {
    let raw = schema.get("description").and_then(Value::as_str)?;
    let collapsed = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let mut chars = collapsed.chars();
    let truncated: String = chars.by_ref().take(MAX_DOC_COMMENT_CHARS).collect();
    if chars.next().is_some() {
        Some(format!("{truncated}…"))
    } else {
        Some(truncated)
    }
}

/// Formats and prints a bridged tool call's output in the requested `CallOutputFormat`.
pub fn print_call_output(output: &BridgeCallOutput, format: CallOutputFormat) {
    match format {
        CallOutputFormat::Envelope => {
            println!(
                "{}",
                serde_json::to_string(output).unwrap_or_else(|_| "{}".to_owned())
            );
        }
        CallOutputFormat::Text => {
            if !output.text.is_empty() {
                println!("{}", output.text);
            } else if let Some(payload) = &output.payload {
                println!(
                    "{}",
                    serde_json::to_string(payload).unwrap_or_else(|_| "null".to_owned())
                );
            }
        }
        CallOutputFormat::Json => {
            let value = output
                .payload
                .clone()
                .unwrap_or_else(|| Value::String(output.text.clone()));
            println!(
                "{}",
                serde_json::to_string(&value).unwrap_or_else(|_| "null".to_owned())
            );
        }
        CallOutputFormat::Default => {
            if let Some(payload) = &output.payload {
                println!(
                    "{}",
                    serde_json::to_string(payload).unwrap_or_else(|_| "null".to_owned())
                );
            } else if !output.text.is_empty() {
                println!("{}", output.text);
            }
        }
    }
}

/// Formats a `BridgeError` to stderr and returns its mapped CLI exit code.
pub fn print_bridge_error(err: &BridgeError, json_mode: bool) -> i32 {
    if json_mode {
        eprintln!(
            "{}",
            serde_json::to_string(err).unwrap_or_else(|_| err.message.clone())
        );
    } else {
        eprintln!("Error [{}]: {}", err.code, err.message);
    }
    err.kind.exit_code()
}

fn send_bridge_request(
    socket: &str,
    token: &str,
    request: &BridgeRequest,
) -> io::Result<BridgeResponse> {
    if token.len() != TOKEN_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid AGENA_TOOL_TOKEN length",
        ));
    }
    let payload = encode_frame(request)?;

    #[cfg(unix)]
    let mut stream = std::os::unix::net::UnixStream::connect(socket)?;

    #[cfg(windows)]
    let mut stream = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(socket)?;

    stream.write_all(token.as_bytes())?;
    stream.write_all(&(payload.len() as u32).to_be_bytes())?;
    stream.write_all(&payload)?;
    stream.flush()?;

    let mut header = [0u8; 4];
    stream.read_exact(&mut header)?;
    let len = u32::from_be_bytes(header) as usize;
    if len > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "bridge response exceeds size limit",
        ));
    }
    let mut bytes = vec![0u8; len];
    stream.read_exact(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrapper_transport_flags_stop_at_the_tool_identifier() {
        assert!(explicitly_targets_server(&s(&[
            "call",
            "--server=x",
            "fs.stat"
        ])));
        assert!(!explicitly_targets_server(&s(&[
            "call",
            "tool.name",
            "--server",
            "schema value"
        ])));
        assert!(!explicitly_targets_server(&s(&[
            "--input",
            "--workspace",
            "tool.name"
        ])));
    }

    #[test]
    fn input_reader_stops_at_frame_limit() {
        let error = read_cli_input(io::repeat(b' ')).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::InvalidData);
    }

    #[test]
    fn parse_call_input_handles_empty_and_objects() {
        assert_eq!(parse_call_input(None, None).unwrap(), serde_json::json!({}));
        assert_eq!(
            parse_call_input(Some("  "), None).unwrap(),
            serde_json::json!({})
        );
        assert_eq!(
            parse_call_input(Some(r#"{"path":"README.md"}"#), None).unwrap(),
            serde_json::json!({"path": "README.md"})
        );
        assert!(parse_call_input(Some("[1,2]"), None).is_err());
        assert!(parse_call_input(Some("{}"), Some("-")).is_err());
    }

    #[test]
    fn compact_schema_renders_required_refs_enums_and_recursion() {
        let schema = serde_json::json!({
            "type": "object",
            "required": ["path"],
            "properties": {
                "mode": {
                    "enum": ["text", "bytes"],
                    "description": "Read mode."
                },
                "path": {
                    "type": "string",
                    "description": "Target file path."
                },
                "limit": {
                    "type": ["integer", "null"]
                },
                "node": {
                    "$ref": "#/$defs/Node"
                },
                "headers": {
                    "type": "object",
                    "additionalProperties": { "type": "string" }
                }
            },
            "$defs": {
                "Node": {
                    "type": "object",
                    "required": ["id"],
                    "properties": {
                        "id": { "type": "string" },
                        "next": { "$ref": "#/$defs/Node" }
                    }
                }
            }
        });
        let rendered = render_compact_schema(&schema);
        // Required field comes first.
        let path_pos = rendered.find("path: string; // Target file path.").unwrap();
        let mode_pos = rendered
            .find("mode?: \"text\" | \"bytes\"; // Read mode.")
            .unwrap();
        assert!(
            path_pos < mode_pos,
            "expected required fields first:\n{rendered}"
        );
        assert!(rendered.contains("limit?: integer | null;"), "{rendered}");
        assert!(
            rendered.contains("headers?: Record<string, string>;"),
            "{rendered}"
        );
        assert!(rendered.contains("next?: Node;"), "{rendered}");

        let text = format_tool_help_text(&[BridgeToolDetail {
            name: "fs.read".to_owned(),
            canonical_name: "agena.fs.read".to_owned(),
            plugin_id: "agena.fs".to_owned(),
            summary: "Read a file.".to_owned(),
            help: "Read a file.".to_owned(),
            tags: vec![],
            input_schema: schema,
            output_schema: Some(serde_json::json!({
                "type": "object",
                "required": ["content"],
                "properties": {
                    "content": { "type": "string" }
                }
            })),
        }]);
        assert!(text.contains("fs.read (agena.fs.read) [agena.fs]"));
        assert!(text.contains("Usage: agena tool fs.read --path <string>"));
        assert!(text.contains("\nInput: {\n"));
        assert!(text.contains("\nOutput: {\n"));
        // Duplicate summary == help should only appear once.
        assert_eq!(text.matches("Read a file.").count(), 1);
    }

    fn s(items: &[&str]) -> Vec<String> {
        items.iter().map(|v| (*v).to_owned()).collect()
    }

    fn sample_detail(name: &str, input_schema: Value) -> BridgeToolDetail {
        BridgeToolDetail {
            name: name.to_owned(),
            canonical_name: format!("agena.{name}"),
            plugin_id: "agena.test".to_owned(),
            summary: "Sample tool".to_owned(),
            help: String::new(),
            tags: vec![],
            input_schema,
            output_schema: None,
        }
    }

    #[test]
    fn cli_flags_parse_kebab_types_booleans_arrays_and_merge_json() {
        let detail = sample_detail(
            "fs.grep",
            serde_json::json!({
                "type": "object",
                "required": ["file_path"],
                "properties": {
                    "file_path": { "type": "string" },
                    "pattern": { "type": "string" },
                    "limit": { "type": ["integer", "null"] },
                    "score": { "type": "number" },
                    "recursive": { "type": "boolean" },
                    "paths": { "type": "array", "items": { "type": "string" } },
                    "meta": { "type": "object" }
                }
            }),
        );

        let CallParseResult::Invocation(inv) = parse_call_invocation(&s(&[
            "fs.grep",
            "--file-path",
            "src/lib.rs",
            "--pattern",
            "-v",
            "--limit=25",
            "--score",
            "0.75",
            "--recursive",
            "--paths",
            "src",
            "--paths",
            "tests",
            "--meta",
            r#"{"k":1}"#,
            "--envelope",
        ]))
        .unwrap() else {
            panic!("expected invocation");
        };
        assert!(inv.needs_tool_schema());
        let ResolvedCall::Invoke { input, format } = inv.resolve_with_schema(&detail).unwrap()
        else {
            panic!("expected invoke");
        };
        assert_eq!(format, CallOutputFormat::Envelope);
        assert_eq!(
            input,
            serde_json::json!({
                "file_path": "src/lib.rs",
                "pattern": "-v",
                "limit": 25,
                "score": 0.75,
                "recursive": true,
                "paths": ["src", "tests"],
                "meta": { "k": 1 }
            })
        );

        // Negated boolean, JSON array shorthand, and base JSON merged with flag override.
        let CallParseResult::Invocation(inv2) = parse_call_invocation(&s(&[
            "fs.grep",
            r#"{"file_path":"a.rs","limit":10}"#,
            "--limit",
            "50",
            "--no-recursive",
            "--paths",
            r#"["x","y"]"#,
        ]))
        .unwrap() else {
            panic!("expected invocation");
        };
        let ResolvedCall::Invoke { input: input2, .. } = inv2.resolve_with_schema(&detail).unwrap()
        else {
            panic!("expected invoke");
        };
        assert_eq!(
            input2,
            serde_json::json!({
                "file_path": "a.rs",
                "limit": 50,
                "recursive": false,
                "paths": ["x", "y"]
            })
        );

        // Per-tool `--help` returns ShowToolHelp.
        let CallParseResult::Invocation(help_inv) =
            parse_call_invocation(&s(&["fs.grep", "--help"])).unwrap()
        else {
            panic!("expected invocation");
        };
        assert_eq!(
            help_inv.resolve_with_schema(&detail).unwrap(),
            ResolvedCall::ShowToolHelp
        );

        // Unknown flag reports available options.
        let CallParseResult::Invocation(bad_inv) =
            parse_call_invocation(&s(&["fs.grep", "--unknown-flag", "1"])).unwrap()
        else {
            panic!("expected invocation");
        };
        let err = bad_inv.resolve_with_schema(&detail).unwrap_err();
        assert!(err.contains("--file-path"), "{err}");
    }

    #[test]
    fn cli_flags_resolve_schema_collision_for_text_field_and_double_dash() {
        let detail = sample_detail(
            "browser.type",
            serde_json::json!({
                "type": "object",
                "required": ["selector", "text"],
                "properties": {
                    "selector": { "type": "string" },
                    "text": { "type": "string" }
                }
            }),
        );

        // `--text` after `<tool>` binds to schema property `text`, while pre-tool `--text` sets output format.
        let CallParseResult::Invocation(inv) = parse_call_invocation(&s(&[
            "--text",
            "browser.type",
            "--selector",
            "#q",
            "--text",
            "@scope/pkg",
        ]))
        .unwrap() else {
            panic!("expected invocation");
        };
        let ResolvedCall::Invoke { input, format } = inv.resolve_with_schema(&detail).unwrap()
        else {
            panic!("expected invoke");
        };
        assert_eq!(format, CallOutputFormat::Text);
        assert_eq!(
            input,
            serde_json::json!({
                "selector": "#q",
                "text": "@scope/pkg"
            })
        );
    }

    #[test]
    fn cli_flags_support_root_oneof_union_schemas() {
        let detail = sample_detail(
            "plan.phase",
            serde_json::json!({
                "oneOf": [
                    {
                        "type": "object",
                        "required": ["action", "note"],
                        "properties": {
                            "action": { "const": "start" },
                            "note": { "type": "string" }
                        }
                    },
                    {
                        "type": "object",
                        "required": ["action", "force"],
                        "properties": {
                            "action": { "const": "close" },
                            "force": { "type": "boolean" }
                        }
                    }
                ]
            }),
        );
        let CallParseResult::Invocation(inv) =
            parse_call_invocation(&s(&["plan.phase", "--action", "close", "--force"])).unwrap()
        else {
            panic!("expected invocation");
        };
        let ResolvedCall::Invoke { input, .. } = inv.resolve_with_schema(&detail).unwrap() else {
            panic!("expected invoke");
        };
        assert_eq!(input, serde_json::json!({"action": "close", "force": true}));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn active_bridge_roundtrips_requests_and_records_receipts() {
        struct EchoBackend;
        impl ShellToolBridgeBackend for EchoBackend {
            fn handle<'a>(
                &'a self,
                request: BridgeRequest,
                _cancel: CancellationToken,
            ) -> BoxFuture<'a, BridgeResponse> {
                Box::pin(async move {
                    match request {
                        BridgeRequest::Call { tool, input } => {
                            BridgeResponse::CallResult(BridgeCallOutput {
                                payload: Some(serde_json::json!({ "tool": tool, "input": input })),
                                text: "ok".to_owned(),
                                truncated: false,
                                attachment_count: 0,
                            })
                        }
                        BridgeRequest::Plugins => BridgeResponse::Plugins { plugins: vec![] },
                        _ => {
                            BridgeResponse::Error(BridgeError::invalid_input("test", "unexpected"))
                        }
                    }
                })
            }
        }

        let bridge = ActiveShellToolBridge::start(Arc::new(EchoBackend), None, None).unwrap();
        let socket = bridge.socket_address.clone();
        let token = bridge.token.clone();
        let response = tokio::task::spawn_blocking(move || {
            send_bridge_request(
                &socket,
                &token,
                &BridgeRequest::Call {
                    tool: "fs.stat".to_owned(),
                    input: serde_json::json!({"path": "README.md"}),
                },
            )
        })
        .await
        .unwrap()
        .unwrap();

        match response {
            BridgeResponse::CallResult(output) => {
                assert_eq!(
                    output.payload,
                    Some(serde_json::json!({"tool": "fs.stat", "input": {"path": "README.md"}}))
                );
            }
            other => panic!("unexpected response: {other:?}"),
        }

        let receipts = bridge.shutdown_and_receipts();
        assert_eq!(receipts.len(), 1);
        assert_eq!(receipts[0].name, "fs.stat");
        assert_eq!(receipts[0].status, BridgeCallStatus::Succeeded);
    }
}
