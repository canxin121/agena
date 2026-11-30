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
    collections::HashMap,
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
const MAX_TOTAL_REQUESTS: usize = 100;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(5);
const CALL_MCP_APP_TOOL: &str = agena_domain::mcp_app_tools::CALL_MCP_APP_TOOL;

/// Exit codes shared by bridge-mode and server-mode `agena tool` invocations.
pub const EXIT_OK: i32 = 0;
pub const EXIT_FAILED: i32 = 1;
pub const EXIT_INVALID_INPUT: i32 = 2;
pub const EXIT_DENIED: i32 = 3;
pub const EXIT_UNSUPPORTED: i32 = 4;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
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
pub struct BridgePluginInfo {
    pub id: String,
    pub version: String,
    pub summary: String,
    pub tool_count: usize,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeToolSummary {
    pub name: String,
    pub canonical_name: String,
    pub plugin_id: String,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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
pub struct BridgeCallOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<Value>,
    pub text: String,
    pub truncated: bool,
    pub attachment_count: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeErrorKind {
    InvalidInput,
    Denied,
    Unsupported,
    Failed,
}

impl BridgeErrorKind {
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
pub struct BridgeError {
    pub code: String,
    pub kind: BridgeErrorKind,
    pub message: String,
}

impl BridgeError {
    pub fn invalid_input(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            kind: BridgeErrorKind::InvalidInput,
            message: message.into(),
        }
    }

    pub fn denied(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            kind: BridgeErrorKind::Denied,
            message: message.into(),
        }
    }

    pub fn unsupported(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            kind: BridgeErrorKind::Unsupported,
            message: message.into(),
        }
    }

    pub fn failed(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            kind: BridgeErrorKind::Failed,
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BridgeCallReceipt {
    pub name: String,
    pub status: BridgeCallStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error_code: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BridgeCallStatus {
    Succeeded,
    Denied,
    Failed,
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
    receipts: Arc<Mutex<Vec<BridgeCallReceipt>>>,
}

impl ActiveShellToolBridge {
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

            let dir = tempfile::Builder::new()
                .prefix("agena-sandbox-tool-bridge-")
                .tempdir()
                .map_err(|error| {
                    ToolError::plugin(format!("create shell tool bridge dir: {error}"))
                })?;
            let _ = std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700));
            let socket_path = dir.path().join("tool.sock");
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
                .and_then(|exe| exe.parent().map(Path::to_path_buf));
            (bin_dir, name.clone(), Listener::Pipe { name, server })
        };

        let receipts = Arc::new(Mutex::new(Vec::new()));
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
        let receipts = std::mem::take(&mut *self.receipts.lock());
        receipts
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

async fn serve(
    mut listener: Listener,
    backend: Arc<dyn ShellToolBridgeBackend>,
    token: String,
    cancel: CancellationToken,
    permission_key: Option<(i64, i64)>,
    receipts: Arc<Mutex<Vec<BridgeCallReceipt>>>,
) {
    let semaphore = Arc::new(Semaphore::new(MAX_CONCURRENT_REQUESTS));
    let total_requests = Arc::new(AtomicUsize::new(0));
    let mut connections = JoinSet::new();

    loop {
        tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                connections.abort_all();
                return;
            }
            _ = connections.join_next(), if !connections.is_empty() => {}
            accepted = listener.accept() => {
                let stream = match accepted {
                    Ok(stream) => stream,
                    Err(error) => {
                        tracing::debug!(%error, "shell tool bridge accept error");
                        tokio::time::sleep(Duration::from_millis(25)).await;
                        continue;
                    }
                };
                let backend = backend.clone();
                let token = token.clone();
                let cancel = cancel.child_token();
                let semaphore = semaphore.clone();
                let total_requests = total_requests.clone();
                let receipts = receipts.clone();
                connections.spawn(async move {
                    let fut = async move {
                        let Ok(_permit) = tokio::select!(
                            biased;
                            _ = cancel.cancelled() => return,
                            permit = semaphore.acquire_owned() => permit,
                        ) else {
                            return;
                        };
                        match stream {
                            #[cfg(unix)]
                            Stream::Unix(socket) => {
                                handle_connection(socket, &backend, &token, cancel, &total_requests, &receipts).await;
                            }
                            #[cfg(windows)]
                            Stream::Pipe(pipe) => {
                                handle_connection(pipe, &backend, &token, cancel, &total_requests, &receipts).await;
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
    total_requests: &AtomicUsize,
    receipts: &Mutex<Vec<BridgeCallReceipt>>,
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

    let count = total_requests.fetch_add(1, Ordering::AcqRel);
    if count >= MAX_TOTAL_REQUESTS {
        let _ = write_response_async(
            &mut stream,
            &BridgeResponse::Error(BridgeError::failed(
                "tool_bridge.request_limit",
                format!(
                    "Reached the limit of {MAX_TOTAL_REQUESTS} `agena tool` calls within one shell command."
                ),
            )),
        )
        .await;
        return;
    }

    let call_name = match &request {
        BridgeRequest::Call { tool, .. } => Some(tool.clone()),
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
                error_code: Some(err.code.clone()),
            },
            _ => BridgeCallReceipt {
                name,
                status: BridgeCallStatus::Failed,
                error_code: Some("tool_bridge.unexpected_response".to_owned()),
            },
        };
        receipts.lock().push(receipt);
    }

    let _ = write_response_async(&mut stream, &response).await;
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

async fn write_response_async<W: AsyncWrite + Unpin>(
    writer: &mut W,
    response: &BridgeResponse,
) -> io::Result<()> {
    let bytes = serde_json::to_vec(response).map_err(io::Error::other)?;
    if bytes.len() > MAX_FRAME_BYTES {
        let fallback = BridgeResponse::Error(BridgeError::failed(
            "tool_bridge.response_too_large",
            "Tool response exceeded the bridge frame limit.",
        ));
        let bytes = serde_json::to_vec(&fallback).map_err(io::Error::other)?;
        writer.write_u32(bytes.len() as u32).await?;
        writer.write_all(&bytes).await?;
        writer.flush().await?;
        return Ok(());
    }
    writer.write_u32(bytes.len() as u32).await?;
    writer.write_all(&bytes).await?;
    writer.flush().await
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

    // Explicit standalone server/session targeting bypasses the active bridge.
    for arg in &args[2..] {
        if let Some(s) = arg.to_str()
            && (s == "--server"
                || s.starts_with("--server=")
                || s == "--server-token"
                || s.starts_with("--server-token=")
                || s == "--server-password"
                || s.starts_with("--server-password=")
                || s == "--session"
                || s.starts_with("--session=")
                || s == "--workspace"
                || s.starts_with("--workspace="))
        {
            return None;
        }
    }

    let str_args: Vec<String> = args[2..]
        .iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    Some(run_bridge_cli(&socket, &token, &str_args))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CallOutputFormat {
    Default,
    Json,
    Text,
    Envelope,
}

fn print_bridge_help() {
    println!(
        "\
Invoke tools in the current Agena session.

Usage:
  agena tool plugins [--json]
  agena tool list [plugin] [--plugin <id>] [--search <query>] [--limit <n>] [--json]
  agena tool help <tool>... [--json]
  agena tool call <tool> [json-args | -] [--input <json>] [--input-file <path|->] [--envelope | --text | --json]

Notes:
  - Pass `-` or `--input-file -` to read JSON arguments from stdin.
  - Default `call` output prints the structured JSON payload (or text if none) for piping to `jq`.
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
        "call" => {
            let mut tool_name: Option<String> = None;
            let mut raw_input: Option<String> = None;
            let mut input_file: Option<String> = None;
            let mut format = CallOutputFormat::Default;
            let mut idx = 1;
            while idx < args.len() {
                match args[idx].as_str() {
                    "-h" | "--help" => {
                        println!(
                            "Usage: agena tool call <tool> [json-args | -] [--input <json>] [--input-file <path|->] [--envelope | --text | --json]"
                        );
                        return EXIT_OK;
                    }
                    "--envelope" => format = CallOutputFormat::Envelope,
                    "--text" => format = CallOutputFormat::Text,
                    "--json" => format = CallOutputFormat::Json,
                    "--input" | "-i" => {
                        idx += 1;
                        let Some(val) = args.get(idx) else {
                            eprintln!("Error: --input requires a JSON object string");
                            return EXIT_INVALID_INPUT;
                        };
                        raw_input = Some(val.clone());
                    }
                    "--input-file" | "-f" => {
                        idx += 1;
                        let Some(val) = args.get(idx) else {
                            eprintln!("Error: --input-file requires a path or `-`");
                            return EXIT_INVALID_INPUT;
                        };
                        input_file = Some(val.clone());
                    }
                    other if other.starts_with("--input=") => {
                        raw_input = Some(other["--input=".len()..].to_owned());
                    }
                    other if other.starts_with("--input-file=") => {
                        input_file = Some(other["--input-file=".len()..].to_owned());
                    }
                    "-" => {
                        if tool_name.is_none() {
                            eprintln!("Error: tool name must precede `-`");
                            return EXIT_INVALID_INPUT;
                        }
                        input_file = Some("-".to_owned());
                    }
                    other if other.starts_with('-') => {
                        eprintln!("Error: unknown option `{other}` for `agena tool call`");
                        return EXIT_INVALID_INPUT;
                    }
                    positional => {
                        if tool_name.is_none() {
                            tool_name = Some(positional.to_owned());
                        } else if raw_input.is_none() {
                            raw_input = Some(positional.to_owned());
                        } else {
                            eprintln!("Error: unexpected extra argument `{positional}`");
                            return EXIT_INVALID_INPUT;
                        }
                    }
                }
                idx += 1;
            }
            let Some(tool) = tool_name else {
                eprintln!("Error: tool name is required: `agena tool call <tool> [json-args]`");
                return EXIT_INVALID_INPUT;
            };
            let input = match parse_call_input(raw_input.as_deref(), input_file.as_deref()) {
                Ok(value) => value,
                Err(message) => {
                    eprintln!("Error: {message}");
                    return EXIT_INVALID_INPUT;
                }
            };
            let json_err = matches!(format, CallOutputFormat::Json | CallOutputFormat::Envelope);
            match send_bridge_request(socket, token, &BridgeRequest::Call { tool, input }) {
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
        other => {
            eprintln!(
                "Error: unknown `agena tool` subcommand `{other}` (expected: plugins, list, help, call)"
            );
            EXIT_INVALID_INPUT
        }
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
    let text = if let Some(path) = input_file {
        if path == "-" {
            let mut buf = String::new();
            io::stdin()
                .read_to_string(&mut buf)
                .map_err(|error| format!("read stdin: {error}"))?;
            buf
        } else {
            std::fs::read_to_string(path)
                .map_err(|error| format!("read input file `{path}`: {error}"))?
        }
    } else if let Some(raw) = raw_input {
        raw.to_owned()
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

pub fn print_tool_help(tools: &[BridgeToolDetail], json_mode: bool) {
    if json_mode {
        println!(
            "{}",
            serde_json::to_string_pretty(tools).unwrap_or_else(|_| "[]".to_owned())
        );
        return;
    }
    for (idx, tool) in tools.iter().enumerate() {
        if idx > 0 {
            println!("\n---\n");
        }
        println!("{} ({})", tool.name, tool.canonical_name);
        println!("Plugin: {}", tool.plugin_id);
        if !tool.summary.is_empty() {
            println!("Summary: {}", tool.summary);
        }
        if !tool.help.is_empty() {
            println!("\n{}", tool.help);
        }
        println!(
            "\nInput schema:\n{}",
            serde_json::to_string_pretty(&tool.input_schema).unwrap_or_default()
        );
        if let Some(output) = &tool.output_schema {
            println!(
                "\nOutput schema:\n{}",
                serde_json::to_string_pretty(output).unwrap_or_default()
            );
        }
    }
}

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
    let payload = serde_json::to_vec(request).map_err(io::Error::other)?;
    if payload.len() > MAX_FRAME_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "bridge request exceeds size limit",
        ));
    }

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
