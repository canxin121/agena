//! Managed local Node.js worker runtime for imported agent plugins opting into
//! `js_runtime: "node"`.
//!
//! Each worker runs as an isolated NDJSON-over-stdio `node` subprocess with:
//! - Minimal sanitized environment (only safe baseline vars + operator-approved
//!   plugin environment variables).
//! - Agena OS process sandbox wrapping whenever sandboxing is active and a
//!   host-prepared `SandboxPolicy` is supplied.
//! - Dedicated protocol channel on stdout with user `console.log` /
//!   `process.stdout.write` redirected to stderr before loading any plugin code,
//!   so third-party libraries can never corrupt JSON frames.
//! - Automatic background stderr capture and forced process teardown on drop,
//!   timeout, or cancellation.

use std::{
    collections::{BTreeMap, HashMap},
    io::{BufRead, BufReader, BufWriter, Read, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command as StdCommand, Stdio},
    sync::{Arc, Mutex, OnceLock, mpsc},
    time::{Duration, Instant},
};

use agena_plugin_sdk::{HostClient, host_api::HostProcessResources};
use agena_process::sandbox::{self, SandboxPolicy};
use serde_json::Value;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader as TokioBufReader},
    process::{Child as TokioChild, ChildStdin as TokioChildStdin, Command as TokioCommand},
};
use tokio_util::sync::CancellationToken;

const MIN_NODE_MAJOR: u32 = 18;
const MAX_PROTOCOL_LINE_BYTES: usize = 8 * 1024 * 1024;
const MAX_STDERR_BYTES: usize = 32 * 1024;
const VERSION_PROBE_TIMEOUT: Duration = Duration::from_secs(5);

/// Resolved local Node.js executable metadata.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeExecutable {
    pub path: PathBuf,
    pub version: String,
    pub major: u32,
    pub minor: u32,
}

impl NodeExecutable {
    /// Additional CLI flags needed for native TypeScript stripping on this Node version.
    pub fn ts_flags(&self) -> &'static [&'static str] {
        // Node 22.6..23.5 requires `--experimental-strip-types`; Node 23.6+ and 24+
        // strip types natively by default.
        if (self.major == 22 && self.minor >= 6) || (self.major == 23 && self.minor < 6) {
            &["--experimental-strip-types"]
        } else {
            &[]
        }
    }
}

static NODE_CACHE: OnceLock<Mutex<BTreeMap<Option<PathBuf>, NodeExecutable>>> = OnceLock::new();

/// Probe whether a usable local `node` executable (>= 18) is available without
/// failing callers that only want status inspection.
pub fn probe_local_node(explicit: Option<&Path>) -> Option<NodeExecutable> {
    resolve_node(explicit).ok()
}

/// Resolve and validate the local `node` executable (minimum Node.js v18).
pub fn resolve_node(explicit: Option<&Path>) -> Result<NodeExecutable, String> {
    let cache_key = explicit.map(Path::to_path_buf);
    let cache = NODE_CACHE.get_or_init(|| Mutex::new(BTreeMap::new()));
    if let Some(cached) = cache
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .get(&cache_key)
        .cloned()
    {
        if cached.path.is_file() {
            return Ok(cached);
        }
    }

    let path = match explicit {
        Some(path) if path.is_absolute() || path.components().count() > 1 => {
            if !path.is_file() {
                return Err(format!(
                    "configured plugins.host.node_path `{}` does not exist",
                    path.display()
                ));
            }
            path.to_path_buf()
        }
        Some(name) => which::which(name).map_err(|_| {
            format!(
                "configured plugins.host.node_path `{}` was not found on PATH",
                name.display()
            )
        })?,
        None => which::which("node").map_err(|_| {
            "local `node` executable was not found on PATH; install Node.js >= 18 or configure `plugins.host.node_path`".to_owned()
        })?,
    };

    let output = probe_node_version(&path)?;
    let (version, major, minor) = parse_node_version(&output)?;
    if major < MIN_NODE_MAJOR {
        return Err(format!(
            "local Node.js `{}` ({version}) is too old; Agena requires Node.js >= v{MIN_NODE_MAJOR}",
            path.display()
        ));
    }

    let resolved = NodeExecutable {
        path,
        version,
        major,
        minor,
    };
    cache
        .lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .insert(cache_key, resolved.clone());
    Ok(resolved)
}

fn probe_node_version(path: &Path) -> Result<String, String> {
    let mut child = StdCommand::new(path)
        .arg("--version")
        .env("NO_COLOR", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|error| format!("failed to launch `{}`: {error}", path.display()))?;
    let deadline = Instant::now() + VERSION_PROBE_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut stdout = String::new();
                let mut stderr = String::new();
                if let Some(mut out) = child.stdout.take() {
                    let _ = out.read_to_string(&mut stdout);
                }
                if let Some(mut err) = child.stderr.take() {
                    let _ = err.read_to_string(&mut stderr);
                }
                if !status.success() {
                    return Err(format!(
                        "`{} --version` exited with {status}: {}",
                        path.display(),
                        stderr.trim()
                    ));
                }
                return Ok(stdout.trim().to_owned());
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(format!("`{} --version` timed out", path.display()));
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Err(error) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("failed waiting on `{}`: {error}", path.display()));
            }
        }
    }
}

fn parse_node_version(raw: &str) -> Result<(String, u32, u32), String> {
    let trimmed = raw.trim();
    let stripped = trimmed.strip_prefix('v').unwrap_or(trimmed);
    let mut parts = stripped.split('.');
    let major: u32 = parts
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("unrecognized Node.js version output: `{trimmed}`"))?;
    let minor: u32 = parts
        .next()
        .and_then(|v| v.parse().ok())
        .ok_or_else(|| format!("unrecognized Node.js version output: `{trimmed}`"))?;
    Ok((trimmed.to_owned(), major, minor))
}

/// Prepare an optional OS sandbox policy for running a local Node.js worker
/// inside an active session. Returns `Ok(None)` when sandboxing is disabled.
pub(crate) async fn prepare_worker_sandbox_policy(
    host: &dyn HostClient,
    package_root: &Path,
    node_path: &Path,
) -> Result<Option<SandboxPolicy>, String> {
    if !sandbox::enabled() {
        return Ok(None);
    }
    let prepared = host
        .prepare_process_sandbox(HostProcessResources {
            cwd: Some(package_root.to_string_lossy().into_owned()),
            require_sandbox: false,
            ..Default::default()
        })
        .await
        .map_err(|error| error.diagnostic_message().to_owned())?;
    let mut policy: SandboxPolicy = serde_json::from_value(prepared.policy)
        .map_err(|_| "invalid host process sandbox policy".to_owned())?;
    if policy.disabled {
        return Ok(None);
    }
    add_node_readonly_paths(&mut policy, package_root, node_path);
    Ok(Some(policy))
}

fn add_node_readonly_paths(policy: &mut SandboxPolicy, package_root: &Path, node_path: &Path) {
    let mut push_unique = |path: PathBuf| {
        if !policy.readonly_paths.contains(&path) {
            policy.readonly_paths.push(path);
        }
    };
    push_unique(package_root.to_path_buf());
    if let Some(bin_dir) = node_path.parent() {
        push_unique(bin_dir.to_path_buf());
        if let Some(prefix_dir) = bin_dir.parent() {
            push_unique(prefix_dir.to_path_buf());
        }
    }
    if let Ok(canon) = node_path.canonicalize() {
        if let Some(bin_dir) = canon.parent() {
            push_unique(bin_dir.to_path_buf());
            if let Some(prefix_dir) = bin_dir.parent() {
                push_unique(prefix_dir.to_path_buf());
            }
        }
    }
}

fn sanitized_worker_env(allowed_env: &BTreeMap<String, String>) -> HashMap<String, String> {
    let ambient: HashMap<String, String> = std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect();
    let mut env = sandbox::sanitize_environment(&ambient);
    env.insert("NO_COLOR".into(), "1".into());
    for (key, value) in allowed_env {
        env.insert(key.clone(), value.clone());
    }
    env
}

/// Blocking NDJSON worker over a persistent local `node` process.
/// Used by `claude_mods::Vm` and `deepseek_commands::Vm` on `BlockingPool`.
pub(crate) struct SyncNodeWorker {
    child: Child,
    stdin: Option<BufWriter<ChildStdin>>,
    lines: mpsc::Receiver<Result<String, String>>,
    stderr: Arc<Mutex<String>>,
}

impl SyncNodeWorker {
    pub(crate) fn spawn(
        node: &NodeExecutable,
        worker_script: &str,
        cwd: &Path,
        allowed_env: &BTreeMap<String, String>,
        sandbox_policy: Option<&SandboxPolicy>,
    ) -> Result<Self, String> {
        let mut command = StdCommand::new(&node.path);
        command.current_dir(cwd);
        for flag in node.ts_flags() {
            command.arg(flag);
        }
        command
            .arg("--input-type=module")
            .arg("-e")
            .arg(worker_script)
            .env_clear()
            .envs(sanitized_worker_env(allowed_env));
        if let Some(policy) = sandbox_policy {
            sandbox::wrap_std_command(&mut command, policy).map_err(|error| {
                format!(
                    "cannot prepare sandboxed Node.js worker launcher: {}",
                    error.kind()
                )
            })?;
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let mut child = command.spawn().map_err(|error| {
            format!(
                "failed to launch Node.js worker `{}`: {error}",
                node.path.display()
            )
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or("Node.js worker stdin pipe unavailable")?;
        let stdout = child
            .stdout
            .take()
            .ok_or("Node.js worker stdout pipe unavailable")?;
        let stderr_pipe = child
            .stderr
            .take()
            .ok_or("Node.js worker stderr pipe unavailable")?;

        let stderr = Arc::new(Mutex::new(String::new()));
        let stderr_capture = Arc::clone(&stderr);
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stderr_pipe);
            let mut buf = [0u8; 4096];
            loop {
                match reader.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let chunk = String::from_utf8_lossy(&buf[..n]);
                        let mut guard = stderr_capture
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner());
                        if guard.len() < MAX_STDERR_BYTES {
                            let remaining = MAX_STDERR_BYTES - guard.len();
                            let slice: String = chunk.chars().take(remaining).collect();
                            guard.push_str(&slice);
                        }
                    }
                }
            }
        });

        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            loop {
                line.clear();
                match reader.read_line(&mut line) {
                    Ok(0) => break,
                    Ok(_) => {
                        if line.len() > MAX_PROTOCOL_LINE_BYTES {
                            let _ = tx.send(Err(
                                "Node.js worker protocol frame exceeded byte limit".into(),
                            ));
                            break;
                        }
                        let trimmed = line.trim_end_matches(['\r', '\n']).to_owned();
                        if trimmed.is_empty() {
                            continue;
                        }
                        if tx.send(Ok(trimmed)).is_err() {
                            break;
                        }
                    }
                    Err(error) => {
                        let _ = tx.send(Err(format!("Node.js worker stdout read failed: {error}")));
                        break;
                    }
                }
            }
        });

        Ok(Self {
            child,
            stdin: Some(BufWriter::new(stdin)),
            lines: rx,
            stderr,
        })
    }

    pub(crate) fn send_json(&mut self, value: &Value) -> Result<(), String> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or("Node.js worker stdin is already closed")?;
        let encoded = serde_json::to_string(value).map_err(|error| error.to_string())?;
        if encoded.len() > MAX_PROTOCOL_LINE_BYTES {
            return Err("Node.js worker request exceeded byte limit".into());
        }
        stdin
            .write_all(encoded.as_bytes())
            .and_then(|()| stdin.write_all(b"\n"))
            .and_then(|()| stdin.flush())
            .map_err(|error| {
                let stderr = self.stderr_summary();
                if stderr.is_empty() {
                    format!("Node.js worker write failed: {error}")
                } else {
                    format!("Node.js worker write failed: {error} ({stderr})")
                }
            })
    }

    pub(crate) fn recv_json_until(
        &mut self,
        deadline: Instant,
        cancel: Option<&CancellationToken>,
    ) -> Result<Value, String> {
        loop {
            if cancel.is_some_and(CancellationToken::is_cancelled) {
                self.kill();
                return Err("Node.js worker cancelled".into());
            }
            let now = Instant::now();
            if now >= deadline {
                self.kill();
                return Err("Node.js worker timed out".into());
            }
            let slice = deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(25));
            match self.lines.recv_timeout(slice) {
                Ok(Ok(line)) => {
                    return serde_json::from_str(&line).map_err(|error| {
                        format!("invalid JSON from Node.js worker: {error}")
                    });
                }
                Ok(Err(error)) => {
                    self.kill();
                    return Err(error);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let status = self
                        .child
                        .try_wait()
                        .ok()
                        .flatten()
                        .map(|s| format!(" ({s})"))
                        .unwrap_or_default();
                    let stderr = self.stderr_summary();
                    return Err(if stderr.is_empty() {
                        format!("Node.js worker exited unexpectedly{status}")
                    } else {
                        format!("Node.js worker exited unexpectedly{status}: {stderr}")
                    });
                }
            }
        }
    }

    pub(crate) fn stderr_summary(&self) -> String {
        self.stderr
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .trim()
            .to_owned()
    }

    pub(crate) fn kill(&mut self) {
        self.stdin = None;
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for SyncNodeWorker {
    fn drop(&mut self) {
        self.kill();
    }
}

/// Async NDJSON worker over a local `node` subprocess (used by async workflow execution).
pub(crate) struct AsyncNodeWorker {
    child: TokioChild,
    stdin: Option<TokioChildStdin>,
    lines: tokio::io::Lines<TokioBufReader<tokio::process::ChildStdout>>,
    stderr: Arc<Mutex<String>>,
}

impl AsyncNodeWorker {
    pub(crate) fn spawn(
        node: &NodeExecutable,
        worker_script: &str,
        cwd: &Path,
        allowed_env: &BTreeMap<String, String>,
        sandbox_policy: Option<&SandboxPolicy>,
    ) -> Result<Self, String> {
        let mut command = TokioCommand::new(&node.path);
        command.current_dir(cwd);
        for flag in node.ts_flags() {
            command.arg(flag);
        }
        command
            .arg("--input-type=module")
            .arg("-e")
            .arg(worker_script)
            .env_clear()
            .envs(sanitized_worker_env(allowed_env));
        if let Some(policy) = sandbox_policy {
            sandbox::wrap_tokio_command(&mut command, policy).map_err(|error| {
                format!(
                    "cannot prepare sandboxed Node.js worker launcher: {}",
                    error.kind()
                )
            })?;
        }
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command.spawn().map_err(|error| {
            format!(
                "failed to launch Node.js worker `{}`: {error}",
                node.path.display()
            )
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or("Node.js worker stdin pipe unavailable")?;
        let stdout = child
            .stdout
            .take()
            .ok_or("Node.js worker stdout pipe unavailable")?;
        let mut stderr_pipe = child
            .stderr
            .take()
            .ok_or("Node.js worker stderr pipe unavailable")?;

        let stderr = Arc::new(Mutex::new(String::new()));
        let stderr_capture = Arc::clone(&stderr);
        tokio::spawn(async move {
            let mut buf = [0u8; 4096];
            loop {
                match stderr_pipe.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let chunk = String::from_utf8_lossy(&buf[..n]);
                        let mut guard = stderr_capture
                            .lock()
                            .unwrap_or_else(|poison| poison.into_inner());
                        if guard.len() < MAX_STDERR_BYTES {
                            let remaining = MAX_STDERR_BYTES - guard.len();
                            let slice: String = chunk.chars().take(remaining).collect();
                            guard.push_str(&slice);
                        }
                    }
                }
            }
        });

        Ok(Self {
            child,
            stdin: Some(stdin),
            lines: TokioBufReader::new(stdout).lines(),
            stderr,
        })
    }

    pub(crate) async fn send_json(&mut self, value: &Value) -> Result<(), String> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or("Node.js worker stdin is already closed")?;
        let encoded = serde_json::to_string(value).map_err(|error| error.to_string())?;
        if encoded.len() > MAX_PROTOCOL_LINE_BYTES {
            return Err("Node.js worker request exceeded byte limit".into());
        }
        stdin
            .write_all(encoded.as_bytes())
            .await
            .map_err(|error| format!("Node.js worker write failed: {error}"))?;
        stdin
            .write_all(b"\n")
            .await
            .map_err(|error| format!("Node.js worker write failed: {error}"))?;
        stdin
            .flush()
            .await
            .map_err(|error| format!("Node.js worker flush failed: {error}"))
    }

    pub(crate) async fn recv_json_until(
        &mut self,
        deadline: Instant,
        cancel: &CancellationToken,
    ) -> Result<Value, String> {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            self.kill().await;
            return Err("Node.js worker timed out".into());
        }
        let line = tokio::select! {
            biased;
            _ = cancel.cancelled() => {
                self.kill().await;
                return Err("Node.js worker cancelled".into());
            }
            _ = tokio::time::sleep(remaining) => {
                self.kill().await;
                return Err("Node.js worker timed out".into());
            }
            next = self.lines.next_line() => {
                next.map_err(|error| format!("Node.js worker stdout read failed: {error}"))?
            }
        };
        let Some(line) = line else {
            let status = self
                .child
                .try_wait()
                .ok()
                .flatten()
                .map(|s| format!(" ({s})"))
                .unwrap_or_default();
            let stderr = self.stderr_summary();
            return Err(if stderr.is_empty() {
                format!("Node.js worker exited unexpectedly{status}")
            } else {
                format!("Node.js worker exited unexpectedly{status}: {stderr}")
            });
        };
        if line.len() > MAX_PROTOCOL_LINE_BYTES {
            self.kill().await;
            return Err("Node.js worker protocol frame exceeded byte limit".into());
        }
        serde_json::from_str(&line)
            .map_err(|error| format!("invalid JSON from Node.js worker: {error}"))
    }

    pub(crate) fn stderr_summary(&self) -> String {
        self.stderr
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .trim()
            .to_owned()
    }

    pub(crate) async fn kill(&mut self) {
        self.stdin = None;
        let _ = self.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_millis(500), self.child.wait()).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_node_versions_and_ts_flags() {
        let (v, major, minor) = parse_node_version("v22.14.0\n").unwrap();
        assert_eq!((v.as_str(), major, minor), ("v22.14.0", 22, 14));
        let exe22 = NodeExecutable {
            path: PathBuf::from("node"),
            version: v,
            major,
            minor,
        };
        assert_eq!(exe22.ts_flags(), &["--experimental-strip-types"]);

        let (v24, major24, minor24) = parse_node_version("v24.12.0").unwrap();
        let exe24 = NodeExecutable {
            path: PathBuf::from("node"),
            version: v24,
            major: major24,
            minor: minor24,
        };
        assert!(exe24.ts_flags().is_empty());
    }
}
