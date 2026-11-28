//! Bounded streaming child-process handles (`$.process.spawn`) strictly
//! wrapped by Agena's process sandbox and cleaned up when the session closes.

use std::{
    collections::BTreeMap,
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use agena_plugin_sdk::{HostClient, host_api::ImportedHookTranscripts};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStderr, ChildStdin, ChildStdout},
    sync::Mutex,
};
use tokio_util::sync::CancellationToken;

use crate::agent_plugin::hooks::{ModProcessOptions, prepare_mod_command};

const MAX_LIVE_PROCESSES: usize = 8;
const MAX_READ_BYTES: usize = 256 * 1024;
const MAX_WRITE_BYTES: usize = 256 * 1024;

struct SpawnedProcess {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: Option<ChildStdout>,
    stderr: Option<ChildStderr>,
}

impl SpawnedProcess {
    async fn kill_and_reap(&mut self) {
        self.stdin = None;
        let _ = self.child.start_kill();
        let _ = tokio::time::timeout(Duration::from_millis(500), self.child.wait()).await;
    }
}

#[derive(Default)]
pub(super) struct ProcessTable {
    entries: Mutex<BTreeMap<String, Arc<Mutex<SpawnedProcess>>>>,
}

impl ProcessTable {
    pub(super) async fn spawn(
        &self,
        host: &dyn HostClient,
        argv: Vec<String>,
        options: ModProcessOptions,
        transcripts: Option<&ImportedHookTranscripts>,
    ) -> Result<Value, String> {
        {
            let entries = self.entries.lock().await;
            if entries.len() >= MAX_LIVE_PROCESSES {
                return Err(format!(
                    "Claude mod process limit reached ({MAX_LIVE_PROCESSES} live handles)"
                ));
            }
        }
        let (mut command, _deadline, _stdin) =
            prepare_mod_command(host, argv, options, transcripts).await?;
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        let mut child = command
            .spawn()
            .map_err(|error| format!("Claude mod process spawn failed: {error}"))?;
        let pid = child.id();
        let stdin = child.stdin.take();
        let stdout = child.stdout.take();
        let stderr = child.stderr.take();
        let id = uuid::Uuid::new_v4().to_string();
        let handle = Arc::new(Mutex::new(SpawnedProcess {
            child,
            stdin,
            stdout,
            stderr,
        }));
        let mut entries = self.entries.lock().await;
        if entries.len() >= MAX_LIVE_PROCESSES {
            drop(entries);
            handle.lock().await.kill_and_reap().await;
            return Err(format!(
                "Claude mod process limit reached ({MAX_LIVE_PROCESSES} live handles)"
            ));
        }
        entries.insert(id.clone(), handle);
        Ok(json!({ "id": id, "pid": pid }))
    }

    pub(super) async fn read(
        &self,
        handle_id: &str,
        max_bytes: Option<usize>,
        timeout_ms: Option<u64>,
        cancel: &CancellationToken,
    ) -> Result<Value, String> {
        let handle = self.get(handle_id).await?;
        let limit = max_bytes.unwrap_or(16 * 1024).clamp(1, MAX_READ_BYTES);
        let wait = Duration::from_millis(timeout_ms.unwrap_or(5_000).min(30_000));
        let mut proc = handle.lock().await;
        let mut stdout_buf = vec![0u8; limit];
        let mut stderr_buf = vec![0u8; limit];
        let mut stdout_len = 0usize;
        let mut stderr_len = 0usize;
        let mut stdout_eof = proc.stdout.is_none();
        let mut stderr_eof = proc.stderr.is_none();

        if !stdout_eof || !stderr_eof {
            let p = &mut *proc;
            let mut drop_stdout = false;
            let mut drop_stderr = false;
            let fut = async {
                match (&mut p.stdout, &mut p.stderr) {
                    (Some(out), Some(err)) => {
                        tokio::select! {
                            res = out.read(&mut stdout_buf) => {
                                match res {
                                    Ok(0) => { stdout_eof = true; drop_stdout = true; }
                                    Ok(n) => stdout_len = n,
                                    Err(e) => return Err(format!("stdout read failed: {e}")),
                                }
                            }
                            res = err.read(&mut stderr_buf) => {
                                match res {
                                    Ok(0) => { stderr_eof = true; drop_stderr = true; }
                                    Ok(n) => stderr_len = n,
                                    Err(e) => return Err(format!("stderr read failed: {e}")),
                                }
                            }
                        }
                    }
                    (Some(out), None) => match out.read(&mut stdout_buf).await {
                        Ok(0) => {
                            stdout_eof = true;
                            drop_stdout = true;
                        }
                        Ok(n) => stdout_len = n,
                        Err(e) => return Err(format!("stdout read failed: {e}")),
                    },
                    (None, Some(err)) => match err.read(&mut stderr_buf).await {
                        Ok(0) => {
                            stderr_eof = true;
                            drop_stderr = true;
                        }
                        Ok(n) => stderr_len = n,
                        Err(e) => return Err(format!("stderr read failed: {e}")),
                    },
                    (None, None) => {}
                }
                Ok::<_, String>(())
            };
            tokio::select! {
                _ = cancel.cancelled() => return Err("process read cancelled".into()),
                res = tokio::time::timeout(wait, fut) => {
                    if let Ok(inner) = res {
                        inner?;
                    }
                }
            }
            if drop_stdout {
                p.stdout = None;
            }
            if drop_stderr {
                p.stderr = None;
            }
        }
        let exit_code = proc
            .child
            .try_wait()
            .ok()
            .flatten()
            .and_then(|status| status.code());
        Ok(json!({
            "stdout": String::from_utf8_lossy(&stdout_buf[..stdout_len]),
            "stderr": String::from_utf8_lossy(&stderr_buf[..stderr_len]),
            "eof": proc.stdout.is_none() && proc.stderr.is_none(),
            "exited": exit_code.is_some(),
            "exitCode": exit_code,
        }))
    }

    pub(super) async fn write(&self, handle_id: &str, data: &str) -> Result<Value, String> {
        if data.len() > MAX_WRITE_BYTES {
            return Err(format!("stdin write exceeds {MAX_WRITE_BYTES} byte limit"));
        }
        let handle = self.get(handle_id).await?;
        let mut proc = handle.lock().await;
        let Some(stdin) = proc.stdin.as_mut() else {
            return Err("process stdin is already closed".into());
        };
        stdin
            .write_all(data.as_bytes())
            .await
            .map_err(|error| format!("stdin write failed: {error}"))?;
        stdin
            .flush()
            .await
            .map_err(|error| format!("stdin flush failed: {error}"))?;
        Ok(json!({ "bytes": data.len() }))
    }

    pub(super) async fn close_stdin(&self, handle_id: &str) -> Result<Value, String> {
        let handle = self.get(handle_id).await?;
        let mut proc = handle.lock().await;
        proc.stdin = None;
        Ok(json!({ "ok": true }))
    }

    pub(super) async fn wait(
        &self,
        handle_id: &str,
        timeout_ms: Option<u64>,
        cancel: &CancellationToken,
    ) -> Result<Value, String> {
        let handle = self.take(handle_id).await?;
        let wait = Duration::from_millis(timeout_ms.unwrap_or(30_000).min(120_000));
        let mut proc = handle.lock().await;
        proc.stdin = None;
        let mut stdout = Vec::new();
        let mut stderr = Vec::new();
        let drain_and_wait = async {
            if let Some(out) = proc.stdout.take() {
                let mut reader = out.take(MAX_READ_BYTES as u64);
                let _ = reader.read_to_end(&mut stdout).await;
            }
            if let Some(err) = proc.stderr.take() {
                let mut reader = err.take(MAX_READ_BYTES as u64);
                let _ = reader.read_to_end(&mut stderr).await;
            }
            proc.child
                .wait()
                .await
                .map_err(|error| format!("process wait failed: {error}"))
        };
        let status = tokio::select! {
            _ = cancel.cancelled() => {
                proc.kill_and_reap().await;
                return Err("process wait cancelled".into());
            }
            res = tokio::time::timeout(wait, drain_and_wait) => match res {
                Ok(inner) => inner?,
                Err(_) => {
                    proc.kill_and_reap().await;
                    return Err("process wait timed out".into());
                }
            }
        };
        Ok(json!({
            "exitCode": status.code().unwrap_or(1),
            "stdout": String::from_utf8_lossy(&stdout),
            "stderr": String::from_utf8_lossy(&stderr),
        }))
    }

    pub(super) async fn kill(&self, handle_id: &str) -> Result<Value, String> {
        let handle = self.take(handle_id).await?;
        handle.lock().await.kill_and_reap().await;
        Ok(json!({ "ok": true }))
    }

    pub(super) fn close_all_nonblocking(&self) {
        if let Ok(mut entries) = self.entries.try_lock() {
            for (_, handle) in std::mem::take(&mut *entries) {
                if let Ok(mut proc) = handle.try_lock() {
                    proc.stdin = None;
                    let _ = proc.child.start_kill();
                }
            }
        }
    }

    async fn get(&self, handle_id: &str) -> Result<Arc<Mutex<SpawnedProcess>>, String> {
        self.entries
            .lock()
            .await
            .get(handle_id)
            .cloned()
            .ok_or_else(|| format!("unknown Claude mod process handle {handle_id:?}"))
    }

    async fn take(&self, handle_id: &str) -> Result<Arc<Mutex<SpawnedProcess>>, String> {
        self.entries
            .lock()
            .await
            .remove(handle_id)
            .ok_or_else(|| format!("unknown Claude mod process handle {handle_id:?}"))
    }
}
