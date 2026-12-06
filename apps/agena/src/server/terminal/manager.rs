use std::{
    collections::{BTreeMap, VecDeque},
    error::Error as _,
    io::{Read, Write},
    path::Path,
    sync::{Arc, LazyLock, Mutex, MutexGuard},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use portable_atomic::AtomicU64;
use std::sync::atomic::Ordering;

use agena_domain::text::{Utf8StreamDecoder, truncate_utf8_suffix};
use axum::{
    Json,
    body::Body,
    extract::{Path as AxumPath, Query, State},
    http::{HeaderMap, StatusCode},
    response::Response,
};
use bytes::Bytes;
use dashmap::DashMap;
use portable_pty::ChildKiller;
use portable_pty::{PtySize, native_pty_system};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use tokio::sync::{Semaphore, broadcast, watch};

use crate::{ApiResult, AppError};

use super::shell::{shell_command, tmux_command};
use crate::server::persistence::db;

const MAX_TERMINAL_SESSIONS: usize = 20;
static TERMINAL_LIFECYCLE_WORKERS: agena_async::BlockingPool = agena_async::BlockingPool::new(8);
static TERMINAL_CONTROL_WORKERS: agena_async::BlockingPool = agena_async::BlockingPool::new(4);
static TERMINAL_IO_WORKERS: agena_async::BlockingPool = agena_async::BlockingPool::new(16);
const TERMINAL_IDLE_TIMEOUT_ENV: &str = "AGENA_SERVER_TERMINAL_IDLE_TIMEOUT_SECS";
const TERMINAL_CLEANUP_INTERVAL: Duration = Duration::from_secs(5 * 60);
const TERMINAL_HEARTBEAT: Duration = Duration::from_secs(15);
const TMUX_SESSION_PREFIX: &str = "agena-";
const TERMINAL_READ_CHUNK_BYTES: usize = 8 * 1024;

// Keep a bounded recent scrollback for resumable streams.
const TERMINAL_HISTORY_MAX_BYTES: usize = 512 * 1024;

// For a fresh stream connection (no `since` cursor), only paint a compact
// tail snapshot to avoid replaying long historical output that visibly races
// upward before settling at the current prompt/screen.
const TERMINAL_INITIAL_SNAPSHOT_MAX_BYTES: usize = 32 * 1024;

fn recover_terminal_mutex<'a, T>(mutex: &'a Mutex<T>, name: &str) -> MutexGuard<'a, T> {
    match mutex.lock() {
        Ok(guard) => guard,
        Err(error) => {
            tracing::error!(
                lock = name,
                diagnostic = %error,
                "terminal state lock was poisoned; recovering its inner state"
            );
            error.into_inner()
        }
    }
}

fn body_error_contains_length_limit(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut current = Some(error);
    while let Some(cause) = current {
        if cause.is::<http_body_util::LengthLimitError>() {
            return true;
        }
        current = cause.source();
    }
    false
}

#[derive(Debug, Error)]
pub enum TerminalError {
    #[error("Maximum terminal sessions reached")]
    LimitReached,
    #[error("Invalid working directory")]
    InvalidWorkingDirectory,
    #[error("Failed to inspect the terminal working directory")]
    WorkingDirectory(#[source] std::io::Error),
    #[error("Terminal session not found")]
    NotFound,
    #[error("Failed to create terminal session")]
    Spawn(#[source] anyhow::Error),
    #[error("Failed to stop terminal session")]
    Kill(#[source] anyhow::Error),
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "lowercase")]
#[derive(Default)]
enum PersistedTerminalBackend {
    #[default]
    Shell,
    Tmux,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PersistedTerminalSession {
    cwd: String,
    cols: u16,
    rows: u16,
    backend: PersistedTerminalBackend,
    updated_at: u64,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PersistedTerminalRegistry {
    sessions: BTreeMap<String, PersistedTerminalSession>,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
enum TerminalBackend {
    Shell,
    Tmux,
}

impl TerminalBackend {
    fn to_persisted(self) -> PersistedTerminalBackend {
        match self {
            Self::Shell => PersistedTerminalBackend::Shell,
            Self::Tmux => PersistedTerminalBackend::Tmux,
        }
    }
}

impl From<PersistedTerminalBackend> for TerminalBackend {
    fn from(value: PersistedTerminalBackend) -> Self {
        match value {
            PersistedTerminalBackend::Shell => Self::Shell,
            PersistedTerminalBackend::Tmux => Self::Tmux,
        }
    }
}

static TMUX_AVAILABLE: LazyLock<bool> =
    LazyLock::new(
        || match std::process::Command::new("tmux").arg("-V").output() {
            Ok(output) => output.status.success(),
            Err(error) => {
                tracing::debug!(
                    diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                        "probe tmux availability",
                        &error,
                    ),
                    "tmux is unavailable"
                );
                false
            }
        },
    );

fn now_millis() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_millis() as u64)
        .unwrap_or(0)
}

fn terminal_idle_timeout() -> Option<Duration> {
    let raw = match std::env::var(TERMINAL_IDLE_TIMEOUT_ENV) {
        Ok(raw) => raw,
        Err(std::env::VarError::NotPresent) => return None,
        Err(error) => {
            tracing::warn!(
                variable = TERMINAL_IDLE_TIMEOUT_ENV,
                diagnostic = %error,
                "terminal idle timeout environment variable could not be decoded"
            );
            return None;
        }
    };

    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    let Ok(secs) = trimmed.parse::<u64>() else {
        tracing::warn!(
            terminal_idle_timeout_secs = trimmed,
            "invalid terminal idle timeout value; disabling timeout"
        );
        return None;
    };

    if secs == 0 {
        return None;
    }

    Some(Duration::from_secs(secs))
}

fn tmux_session_name(session_id: &str) -> String {
    format!("{TMUX_SESSION_PREFIX}{session_id}")
}

fn tmux_has_session(session_name: &str) -> bool {
    match std::process::Command::new("tmux")
        .arg("has-session")
        .arg("-t")
        .arg(session_name)
        .output()
    {
        Ok(output) => output.status.success(),
        Err(error) => {
            tracing::warn!(
                tmux_session = session_name,
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "query a tmux terminal session",
                    &error,
                ),
                "tmux terminal session availability could not be determined"
            );
            false
        }
    }
}

fn tmux_kill_session(session_name: &str) -> anyhow::Result<()> {
    let output = std::process::Command::new("tmux")
        .arg("kill-session")
        .arg("-t")
        .arg(session_name)
        .output()
        .map_err(|error| {
            anyhow::anyhow!(
                "failed to execute tmux while stopping terminal session `{session_name}`: {}",
                agena_failure::diagnostic::format_error_chain(&error)
            )
        })?;
    if output.status.success() {
        return Ok(());
    }
    let stderr = String::from_utf8_lossy(&output.stderr);
    // A detached/terminated terminal can disappear between the PTY wait
    // notification and an explicit restart/delete. This is already the
    // desired postcondition, not a failure that should turn cleanup into HTTP
    // 500. Keep unexpected tmux errors visible instead of ignoring all 1s.
    if tmux_target_is_missing(&stderr) {
        return Ok(());
    }
    Err(anyhow::anyhow!(
        "tmux could not stop terminal session `{session_name}` (status {}): {}",
        output.status,
        stderr.trim()
    ))
}

fn tmux_target_is_missing(stderr: &str) -> bool {
    let message = stderr.trim();
    message.starts_with("can't find session:")
        || message.starts_with("no server running on ")
        || (message.starts_with("error connecting to ")
            && message.ends_with(" (No such file or directory)"))
}

#[cfg(test)]
mod tmux_cleanup_contract_tests {
    use super::tmux_target_is_missing;

    #[test]
    fn only_explicit_missing_session_diagnostics_are_idempotent() {
        assert!(tmux_target_is_missing("can't find session: agena-test"));
        assert!(tmux_target_is_missing(
            "no server running on /tmp/tmux-test/default"
        ));
        assert!(tmux_target_is_missing(
            "error connecting to /tmp/test-owned-tmux/tmux-1000/default (No such file or directory)"
        ));
        assert!(!tmux_target_is_missing(
            "error connecting to /tmp/test-owned-tmux/tmux-1000/default (Permission denied)"
        ));
        for message in [
            "permission denied",
            "can't open /tmp/tmux: permission denied",
            "unknown option",
            "failed to connect to tmux socket",
            "server exited unexpectedly",
        ] {
            assert!(!tmux_target_is_missing(message), "{message}");
        }
    }
}

async fn load_session_registry_from_store(
    db: &crate::server::persistence::db::ServerStateDb,
) -> Result<PersistedTerminalRegistry, String> {
    match db
        .get_json::<PersistedTerminalRegistry>(
            crate::server::persistence::db::KV_KEY_TERMINAL_SESSION_REGISTRY,
        )
        .await
    {
        Ok(Some(registry)) => return Ok(registry),
        Ok(None) => {}
        Err(error) => {
            return Err(format!(
                "persisted terminal session registry does not match this Agena build; delete the server-state database and recreate current state: {error}"
            ));
        }
    }

    let registry = PersistedTerminalRegistry::default();
    db.set_json(
        crate::server::persistence::db::KV_KEY_TERMINAL_SESSION_REGISTRY,
        registry.clone(),
    )
    .await
    .map_err(|error| format!("failed to initialize current terminal session registry: {error}"))?;
    Ok(registry)
}

const TERMINAL_REGISTRY_FLUSH_DEBOUNCE: Duration = Duration::from_millis(180);
const TERMINAL_REGISTRY_FLUSH_RETRY_DELAY: Duration = Duration::from_millis(1200);

#[derive(Debug, Default)]
struct TerminalRegistryFlushQueue {
    pending: Option<PersistedTerminalRegistry>,
    worker_running: bool,
}

#[derive(Clone)]
pub struct TerminalManager {
    db: Arc<crate::server::persistence::db::ServerStateDb>,
    sessions: Arc<DashMap<String, Arc<TerminalSession>>>,
    session_registry: Arc<Mutex<PersistedTerminalRegistry>>,
    registry_flush_queue: Arc<Mutex<TerminalRegistryFlushQueue>>,
    restore_lock: Arc<Mutex<()>>,
    idle_timeout: Option<Duration>,
    prefer_tmux: bool,
}

impl TerminalManager {
    pub async fn new(
        db: Arc<crate::server::persistence::db::ServerStateDb>,
    ) -> Result<Self, String> {
        let session_registry = load_session_registry_from_store(db.as_ref()).await?;
        let prefer_tmux = TERMINAL_LIFECYCLE_WORKERS
            .run(|| *TMUX_AVAILABLE)
            .await
            .map_err(|error| format!("tmux probe worker failed: {error}"))?;
        let idle_timeout = terminal_idle_timeout();

        if prefer_tmux {
            tracing::info!("terminal persistence backend: tmux");
        } else {
            tracing::warn!(
                "tmux not found; terminal sessions will be restored as fresh shells after restart"
            );
        }

        Ok(Self {
            db,
            sessions: Arc::new(DashMap::new()),
            session_registry: Arc::new(Mutex::new(session_registry)),
            registry_flush_queue: Arc::new(Mutex::new(TerminalRegistryFlushQueue::default())),
            restore_lock: Arc::new(Mutex::new(())),
            idle_timeout,
            prefer_tmux,
        })
    }

    fn queue_registry_flush(&self, registry: PersistedTerminalRegistry) {
        let mut should_spawn = false;
        let mut queue = self.registry_flush_queue.lock().unwrap_or_else(|error| {
            tracing::error!(
                diagnostic = %error,
                "terminal registry flush queue lock is poisoned; recovering queued persistence state"
            );
            error.into_inner()
        });
        queue.pending = Some(registry);
        if !queue.worker_running {
            queue.worker_running = true;
            should_spawn = true;
        }
        drop(queue);

        if !should_spawn {
            return;
        }

        let db = self.db.clone();
        let queue = self.registry_flush_queue.clone();
        tokio::spawn(async move {
            loop {
                tokio::time::sleep(TERMINAL_REGISTRY_FLUSH_DEBOUNCE).await;

                let pending = queue
                    .lock()
                    .unwrap_or_else(|error| {
                        tracing::error!(
                            diagnostic = %error,
                            "terminal registry flush queue lock is poisoned; recovering pending persistence state"
                        );
                        error.into_inner()
                    })
                    .pending
                    .take();

                let Some(candidate) = pending else {
                    let mut q = queue.lock().unwrap_or_else(|error| {
                        tracing::error!(
                            diagnostic = %error,
                            "terminal registry flush queue lock is poisoned while stopping the worker; recovering state"
                        );
                        error.into_inner()
                    });
                    if q.pending.is_none() {
                        q.worker_running = false;
                        break;
                    }
                    continue;
                };

                if let Err(error) = db
                    .set_json(
                        crate::server::persistence::db::KV_KEY_TERMINAL_SESSION_REGISTRY,
                        candidate.clone(),
                    )
                    .await
                {
                    tracing::warn!(
                        target: "agena.terminal",
                        error = %error,
                        "failed to persist terminal session registry; will retry"
                    );

                    {
                        let mut q = queue.lock().unwrap_or_else(|lock_error| {
                            tracing::error!(
                                diagnostic = %lock_error,
                                "terminal registry flush queue lock is poisoned while scheduling a retry; recovering state"
                            );
                            lock_error.into_inner()
                        });
                        if q.pending.is_none() {
                            q.pending = Some(candidate);
                        }
                    }

                    tokio::time::sleep(TERMINAL_REGISTRY_FLUSH_RETRY_DELAY).await;
                    continue;
                }
            }
        });
    }

    fn persist_registry_with<F>(&self, mutator: F) -> bool
    where
        F: FnOnce(&mut PersistedTerminalRegistry) -> bool,
    {
        let snapshot = {
            let mut guard = self.session_registry.lock().unwrap_or_else(|error| {
                tracing::error!(
                    diagnostic = %error,
                    "terminal session registry lock is poisoned; recovering persisted state"
                );
                error.into_inner()
            });
            if !mutator(&mut guard) {
                return false;
            }
            guard.clone()
        };

        self.queue_registry_flush(snapshot);

        true
    }

    fn persisted_session(&self, session_id: &str) -> Option<PersistedTerminalSession> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return None;
        }
        let guard = recover_terminal_mutex(&self.session_registry, "persisted session registry");
        guard.sessions.get(sid).cloned()
    }

    fn upsert_persisted_session(
        &self,
        session_id: &str,
        cwd: &str,
        cols: u16,
        rows: u16,
        backend: PersistedTerminalBackend,
    ) {
        let sid = session_id.trim();
        if sid.is_empty() {
            return;
        }

        let sid = sid.to_string();
        let cwd = cwd.to_string();
        self.persist_registry_with(move |registry| {
            let next = PersistedTerminalSession {
                cwd,
                cols,
                rows,
                backend,
                updated_at: now_millis(),
            };

            match registry.sessions.get(&sid) {
                Some(current)
                    if current.cwd == next.cwd
                        && current.cols == next.cols
                        && current.rows == next.rows
                        && current.backend == next.backend =>
                {
                    false
                }
                _ => {
                    registry.sessions.insert(sid.clone(), next);
                    true
                }
            }
        });
    }

    fn remove_persisted_session(&self, session_id: &str) -> bool {
        let sid = session_id.trim();
        if sid.is_empty() {
            return false;
        }

        let sid = sid.to_string();
        self.persist_registry_with(move |registry| registry.sessions.remove(&sid).is_some())
    }

    fn handle_session_exit(&self, session_id: &str, session: &TerminalSession) {
        // A stopped tmux client may exit *after* the same persisted session
        // has been restored with a fresh PTY. A stale exit worker must never
        // remove the successor or its registry entry. Share the restoration
        // gate with create/stop/delete and check exact Arc identity.
        let _restore_guard = recover_terminal_mutex(&self.restore_lock, "terminal exit cleanup");
        let is_current = self
            .sessions
            .get(session_id)
            .is_some_and(|current| std::ptr::eq(current.value().as_ref(), session));
        if !is_current {
            return;
        }
        self.sessions.remove(session_id);
        if session.keep_persisted_entry_after_exit() {
            return;
        }
        self.remove_persisted_session(session_id);
    }

    fn track_session_lifecycle(&self, session_id: String, session: Arc<TerminalSession>) {
        let manager = self.clone();
        let mut exit_rx = session.subscribe_exit();
        tokio::spawn(async move {
            if !*exit_rx.borrow() {
                while exit_rx.changed().await.is_ok() {
                    if *exit_rx.borrow() {
                        break;
                    }
                }
            }
            if let Err(error) = TERMINAL_CONTROL_WORKERS
                .run(move || manager.handle_session_exit(&session_id, session.as_ref()))
                .await
            {
                tracing::error!(%error, "terminal exit cleanup worker failed");
            }
        });
    }

    fn try_restore_session(&self, session_id: &str) -> Option<Arc<TerminalSession>> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return None;
        }

        if self.sessions.len() >= MAX_TERMINAL_SESSIONS {
            return None;
        }

        let _restore_guard = recover_terminal_mutex(&self.restore_lock, "session restore");
        if self.sessions.len() >= MAX_TERMINAL_SESSIONS {
            return None;
        }

        if let Some(existing) = self.sessions.get(sid) {
            return Some(existing.value().clone());
        }

        let persisted = self.persisted_session(sid)?;
        let cwd = persisted.cwd.clone();

        let cwd_meta = match std::fs::metadata(&cwd) {
            Ok(metadata) => metadata,
            Err(error) => {
                tracing::warn!(
                    session_id = sid,
                    diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                        "inspect a persisted terminal working directory during restore",
                        &error,
                    ),
                    "persisted terminal session could not be restored and will be removed"
                );
                self.remove_persisted_session(sid);
                return None;
            }
        };
        if !cwd_meta.is_dir() {
            self.remove_persisted_session(sid);
            return None;
        }

        let session = match TerminalSession::spawn(
            sid.to_string(),
            cwd.clone(),
            persisted.cols,
            persisted.rows,
            self.prefer_tmux,
        ) {
            Ok(session) => session,
            Err(error) => {
                tracing::warn!(session_id = sid, error = %error, "failed to restore terminal session");
                return None;
            }
        };

        self.sessions.insert(sid.to_string(), session.clone());
        self.track_session_lifecycle(sid.to_string(), session.clone());
        self.upsert_persisted_session(
            sid,
            &cwd,
            persisted.cols,
            persisted.rows,
            session.backend().to_persisted(),
        );
        Some(session)
    }

    pub fn spawn_cleanup_task(self: Arc<Self>) {
        let Some(idle_timeout) = self.idle_timeout else {
            tracing::info!("terminal idle timeout disabled");
            return;
        };

        let manager = Arc::downgrade(&self);
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(TERMINAL_CLEANUP_INTERVAL);
            loop {
                ticker.tick().await;
                let Some(manager) = manager.upgrade() else {
                    break;
                };
                let now = Instant::now();
                let mut to_remove = Vec::new();
                for entry in manager.sessions.iter() {
                    let idle = {
                        let last = recover_terminal_mutex(
                            &entry.value().last_activity,
                            "session last activity",
                        );
                        now.duration_since(*last)
                    };
                    if idle > idle_timeout {
                        to_remove.push(entry.key().clone());
                    }
                }

                for id in to_remove {
                    if let Some((_, session)) = manager.sessions.remove(&id) {
                        tracing::info!("Cleaning up idle terminal session: {}", id);
                        let stopped = TERMINAL_CONTROL_WORKERS.run(move || session.kill()).await;
                        if let Err(error) =
                            stopped.unwrap_or_else(|error| Err(anyhow::Error::new(error)))
                        {
                            tracing::error!(
                                session_id = id,
                                diagnostic = %agena_failure::diagnostic::format_error_chain(error.as_ref()),
                                "failed to stop an idle terminal session"
                            );
                        }
                        manager.remove_persisted_session(&id);
                    }
                }
            }
        });
    }

    pub fn get(&self, session_id: &str) -> Option<Arc<TerminalSession>> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return None;
        }

        if let Some(existing) = self.sessions.get(sid) {
            return Some(existing.value().clone());
        }

        self.try_restore_session(sid)
    }

    pub async fn get_async(&self, session_id: &str) -> ApiResult<Option<Arc<TerminalSession>>> {
        // Already-running sessions have a memory-only fast path. Restore can
        // lock, stat files, launch a native PTY and invoke tmux.
        if let Some(session) = self.sessions.get(session_id.trim()) {
            return Ok(Some(Arc::clone(session.value())));
        }
        let manager = self.clone();
        let session_id = session_id.to_owned();
        TERMINAL_LIFECYCLE_WORKERS
            .run(move || manager.get(&session_id))
            .await
            .map_err(|error| AppError::internal_error(&error))
    }

    pub async fn peek_info_async(&self, session_id: &str) -> ApiResult<Option<(String, bool)>> {
        if let Some(session) = self.sessions.get(session_id.trim()) {
            return Ok(Some((session.cwd.clone(), true)));
        }
        let manager = self.clone();
        let session_id = session_id.to_owned();
        TERMINAL_LIFECYCLE_WORKERS
            .run(move || manager.peek_info(&session_id))
            .await
            .map_err(|error| AppError::internal_error(&error))
    }

    pub async fn kill_session_async(&self, session_id: &str) -> Result<(), TerminalError> {
        let manager = self.clone();
        let session_id = session_id.to_owned();
        TERMINAL_CONTROL_WORKERS
            .run(move || manager.kill_session(&session_id))
            .await
            .map_err(|error| TerminalError::Kill(anyhow::Error::new(error)))?
    }

    pub async fn stop_session_async(&self, session_id: &str) -> Result<(), TerminalError> {
        let manager = self.clone();
        let session_id = session_id.to_owned();
        TERMINAL_CONTROL_WORKERS
            .run(move || manager.stop_session(&session_id))
            .await
            .map_err(|error| TerminalError::Kill(anyhow::Error::new(error)))?
    }

    pub fn peek_info(&self, session_id: &str) -> Option<(String, bool)> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return None;
        }

        if let Some(existing) = self.sessions.get(sid) {
            return Some((existing.value().cwd.clone(), true));
        }

        let persisted = self.persisted_session(sid)?;
        match std::fs::metadata(&persisted.cwd) {
            Ok(meta) if !meta.is_dir() => {
                self.remove_persisted_session(sid);
                return None;
            }
            Ok(_) => {}
            Err(error) => {
                tracing::warn!(
                    session_id = sid,
                    diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                        "inspect a persisted terminal working directory for session metadata",
                        &error,
                    ),
                    "persisted terminal metadata is unavailable and will be removed"
                );
                self.remove_persisted_session(sid);
                return None;
            }
        }

        Some((persisted.cwd, false))
    }

    pub async fn create(
        &self,
        cwd: String,
        cols: u16,
        rows: u16,
    ) -> Result<TerminalCreateResponse, TerminalError> {
        if self.sessions.len() >= MAX_TERMINAL_SESSIONS {
            return Err(TerminalError::LimitReached);
        }

        let meta = tokio::fs::metadata(&cwd)
            .await
            .map_err(TerminalError::WorkingDirectory)?;
        if !meta.is_dir() {
            return Err(TerminalError::InvalidWorkingDirectory);
        }

        let manager = self.clone();
        TERMINAL_LIFECYCLE_WORKERS
            .run(move || {
                // Creation and restoration share the capacity check. Publish inside
                // the worker so caller cancellation cannot leave an untracked PTY.
                let _create_guard = recover_terminal_mutex(&manager.restore_lock, "session create");
                if manager.sessions.len() >= MAX_TERMINAL_SESSIONS {
                    return Err(TerminalError::LimitReached);
                }
                let session_id = crate::server::issue_token();
                let session = TerminalSession::spawn(
                    session_id.clone(),
                    cwd.clone(),
                    cols,
                    rows,
                    manager.prefer_tmux,
                )
                .map_err(TerminalError::Spawn)?;

                let backend = session.backend().to_persisted();

                manager.sessions.insert(session_id.clone(), session.clone());
                manager.track_session_lifecycle(session_id.clone(), session);
                manager.upsert_persisted_session(&session_id, &cwd, cols, rows, backend);

                Ok(TerminalCreateResponse {
                    session_id,
                    cols,
                    rows,
                })
            })
            .await
            .map_err(|error| TerminalError::Spawn(anyhow::Error::new(error)))?
    }

    pub fn remember_dimensions(&self, session_id: &str, cols: u16, rows: u16) {
        let sid = session_id.trim();
        if sid.is_empty() {
            return;
        }

        let sid = sid.to_string();
        self.persist_registry_with(move |registry| {
            let Some(entry) = registry.sessions.get_mut(&sid) else {
                return false;
            };

            if entry.cols == cols && entry.rows == rows {
                return false;
            }

            entry.cols = cols;
            entry.rows = rows;
            entry.updated_at = now_millis();
            true
        });
    }

    pub fn kill_session(&self, session_id: &str) -> Result<(), TerminalError> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Err(TerminalError::NotFound);
        }
        let _restore_guard = recover_terminal_mutex(&self.restore_lock, "terminal delete");

        if let Some((_, session)) = self.sessions.remove(sid) {
            session.kill().map_err(TerminalError::Kill)?;
            self.remove_persisted_session(sid);
            return Ok(());
        }

        let Some(persisted) = self.persisted_session(sid) else {
            return Err(TerminalError::NotFound);
        };

        if persisted.backend == PersistedTerminalBackend::Tmux {
            tmux_kill_session(&tmux_session_name(sid)).map_err(TerminalError::Kill)?;
        }

        self.remove_persisted_session(sid);
        Ok(())
    }

    pub fn stop_session(&self, session_id: &str) -> Result<(), TerminalError> {
        let sid = session_id.trim();
        if sid.is_empty() {
            return Err(TerminalError::NotFound);
        }
        let _restore_guard = recover_terminal_mutex(&self.restore_lock, "terminal stop");

        if let Some((_, session)) = self.sessions.remove(sid) {
            session.stop_runtime().map_err(TerminalError::Kill)?;
            return Ok(());
        }

        // If we still have a persisted entry, treat stop as a no-op.
        if self.persisted_session(sid).is_some() {
            return Ok(());
        }

        Err(TerminalError::NotFound)
    }
}

pub struct TerminalSession {
    pub cwd: String,
    pub last_activity: Mutex<Instant>,
    master: Mutex<Box<dyn portable_pty::MasterPty + Send>>,
    writer: Mutex<Box<dyn Write + Send>>,
    blocking_io: Arc<Semaphore>,
    killer: Mutex<Box<dyn ChildKiller + Send + Sync>>,
    tx: broadcast::Sender<TerminalEvent>,
    exit_state: watch::Sender<bool>,
    backend: TerminalBackend,
    tmux_session_name: Option<String>,

    // Keep a bounded history of recent output for new subscribers.
    seq: AtomicU64,
    history: Arc<Mutex<TerminalHistory>>,
}

#[derive(Debug, Clone)]
enum TerminalEvent {
    Data {
        seq: u64,
        data: String,
    },
    Exit {
        exit_code: Option<i32>,
        signal: Option<i32>,
    },
}

#[derive(Debug, Default)]
struct TerminalHistory {
    chunks: VecDeque<(u64, String)>,
    bytes: usize,
}

impl TerminalHistory {
    fn push(&mut self, seq: u64, chunk: String) {
        self.bytes += chunk.len();
        self.chunks.push_back((seq, chunk));
        while self.bytes > TERMINAL_HISTORY_MAX_BYTES
            && let Some((_, old)) = self.chunks.pop_front()
        {
            self.bytes -= old.len();
        }
    }
}

fn read_terminal_output(
    reader: &mut dyn Read,
    mut on_chunk: impl FnMut(String),
) -> std::io::Result<()> {
    let mut decoder = Utf8StreamDecoder::new();
    let mut buf = [0u8; TERMINAL_READ_CHUNK_BYTES];
    let result = loop {
        match reader.read(&mut buf) {
            Ok(0) => break Ok(()),
            Ok(n) => on_chunk(decoder.push(&buf[..n])),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => break Err(error),
        }
    };
    let tail = decoder.finish();
    if !tail.is_empty() {
        on_chunk(tail);
    }
    result
}

impl TerminalSession {
    fn spawn(
        session_id: String,
        cwd: String,
        cols: u16,
        rows: u16,
        prefer_tmux: bool,
    ) -> Result<Arc<Self>, anyhow::Error> {
        let pty_system = native_pty_system();
        let pair = pty_system.openpty(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })?;

        let mut backend = TerminalBackend::Shell;
        let mut tmux_session_name_value = None;
        let shell = shell_command(&cwd);

        let child = if prefer_tmux {
            let tmux_name = tmux_session_name(&session_id);
            let tmux_cmd = tmux_command(&tmux_name, &cwd, &shell);

            match pair.slave.spawn_command(tmux_cmd) {
                Ok(child) => {
                    backend = TerminalBackend::Tmux;
                    tmux_session_name_value = Some(tmux_name);
                    child
                }
                Err(error) => {
                    tracing::warn!(
                        session_id,
                        error = %error,
                        "failed to spawn tmux-backed terminal; falling back to shell"
                    );

                    pair.slave.spawn_command(shell)?
                }
            }
        } else {
            pair.slave.spawn_command(shell)?
        };

        let killer = child.clone_killer();
        drop(pair.slave);

        let reader = pair.master.try_clone_reader()?;
        let writer = pair.master.take_writer()?;
        let master = pair.master;

        let (tx, _rx) = broadcast::channel::<TerminalEvent>(1024);
        let (exit_state, _exit_state_rx) = watch::channel(false);

        let session = Arc::new(Self {
            cwd,
            last_activity: Mutex::new(Instant::now()),
            master: Mutex::new(master),
            writer: Mutex::new(writer),
            blocking_io: Arc::new(Semaphore::new(1)),
            killer: Mutex::new(killer),
            tx,
            exit_state,
            backend,
            tmux_session_name: tmux_session_name_value,

            seq: AtomicU64::new(0),
            history: Arc::new(Mutex::new(TerminalHistory::default())),
        });

        if let Err(error) = Self::spawn_reader_task(session.clone(), reader) {
            session.stop_runtime()?;
            return Err(error.into());
        }
        if let Err(error) = Self::spawn_wait_task(session.clone(), child) {
            session.stop_runtime()?;
            return Err(error.into());
        }

        Ok(session)
    }

    fn backend(&self) -> TerminalBackend {
        self.backend
    }

    fn keep_persisted_entry_after_exit(&self) -> bool {
        match self.backend {
            // Shell sessions cannot survive a backend restart, but keep the
            // registry entry so we can transparently restore a new shell.
            TerminalBackend::Shell => true,
            TerminalBackend::Tmux => {
                let Some(name) = self.tmux_session_name.as_deref() else {
                    return false;
                };

                tmux_has_session(name)
            }
        }
    }

    fn spawn_reader_task(
        session: Arc<Self>,
        mut reader: Box<dyn Read + Send>,
    ) -> std::io::Result<()> {
        // PTY reads last for the lifetime of a session. Dedicated threads keep
        // them out of Tokio's shared blocking pool; session capacity bounds them.
        std::thread::Builder::new().name("agena-ui-pty-read".into()).spawn(move || {
            let result = read_terminal_output(&mut *reader, |chunk| {
                *recover_terminal_mutex(&session.last_activity, "session last activity") =
                    Instant::now();
                if chunk.is_empty() {
                    return;
                }
                let seq = session.seq.fetch_add(1, Ordering::Relaxed) + 1;
                recover_terminal_mutex(&session.history, "session history").push(seq, chunk.clone());
                if session.tx.send(TerminalEvent::Data { seq, data: chunk }).is_err() {
                    tracing::debug!(
                        terminal_cwd = %session.cwd,
                        "terminal output had no active event subscribers; it remains available in history"
                    );
                }
            });
            if let Err(error) = result {
                tracing::error!(
                    terminal_cwd = %session.cwd,
                    diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                        "failed to read from the terminal PTY",
                        &error,
                    ),
                    "terminal PTY reader stopped after an I/O failure"
                );
            }
        }).map(|_| ())
    }

    fn spawn_wait_task(
        session: Arc<Self>,
        mut child: Box<dyn portable_pty::Child + Send + Sync>,
    ) -> std::io::Result<()> {
        std::thread::Builder::new().name("agena-ui-pty-wait".into()).spawn(move || {
            // Wait for the child process to exit.
            let status = child.wait();
            let (exit_code, signal) = match status {
                Ok(status) => {
                    // portable-pty exposes a numeric exit code but doesn't reliably expose
                    // signal details across platforms; keep it null.
                    (Some(status.exit_code() as i32), None)
                }
                Err(error) => {
                    tracing::error!(
                        terminal_cwd = %session.cwd,
                        diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                            "failed to wait for the terminal child process",
                            &error,
                        ),
                        "terminal child wait failed"
                    );
                    (None, None)
                }
            };
            // Preserve the exit state even before lifecycle tracking subscribes.
            session.exit_state.send_replace(true);
            if session
                .tx
                .send(TerminalEvent::Exit { exit_code, signal })
                .is_err()
            {
                tracing::debug!(
                    terminal_cwd = %session.cwd,
                    "terminal exit event had no active subscribers"
                );
            }
        }).map(|_| ())
    }

    pub async fn write(self: &Arc<Self>, data: Bytes) -> Result<(), anyhow::Error> {
        let permit = Arc::clone(&self.blocking_io)
            .acquire_owned()
            .await
            .map_err(|error| {
                anyhow::anyhow!(agena_failure::diagnostic::format_error_chain_with_context(
                    "acquire terminal write worker",
                    &error,
                ))
            })?;
        let session = Arc::clone(self);
        TERMINAL_IO_WORKERS
            .run(move || {
                let _permit = permit;
                session.write_blocking(data)
            })
            .await
            .map_err(|error| {
                anyhow::anyhow!(agena_failure::diagnostic::format_error_chain_with_context(
                    "terminal write worker failed",
                    &error,
                ))
            })?
    }

    fn write_blocking(&self, data: Bytes) -> Result<(), anyhow::Error> {
        *recover_terminal_mutex(&self.last_activity, "session last activity") = Instant::now();
        let mut writer = recover_terminal_mutex(&self.writer, "PTY writer");
        writer.write_all(&data)?;
        writer.flush()?;
        Ok(())
    }

    pub async fn resize(self: &Arc<Self>, cols: u16, rows: u16) -> Result<(), anyhow::Error> {
        let permit = Arc::clone(&self.blocking_io)
            .acquire_owned()
            .await
            .map_err(|error| {
                anyhow::anyhow!(agena_failure::diagnostic::format_error_chain_with_context(
                    "acquire terminal resize worker",
                    &error,
                ))
            })?;
        let session = Arc::clone(self);
        TERMINAL_IO_WORKERS
            .run(move || {
                let _permit = permit;
                session.resize_blocking(cols, rows)
            })
            .await
            .map_err(|error| {
                anyhow::anyhow!(agena_failure::diagnostic::format_error_chain_with_context(
                    "terminal resize worker failed",
                    &error,
                ))
            })?
    }

    fn resize_blocking(&self, cols: u16, rows: u16) -> Result<(), anyhow::Error> {
        *recover_terminal_mutex(&self.last_activity, "session last activity") = Instant::now();
        let master = recover_terminal_mutex(&self.master, "PTY master");
        master.resize(PtySize {
            rows,
            cols,
            pixel_width: 0,
            pixel_height: 0,
        })?;
        Ok(())
    }

    fn kill_pty_child(&self) -> Result<(), anyhow::Error> {
        match recover_terminal_mutex(&self.killer, "PTY child killer").kill() {
            Ok(()) => Ok(()),
            Err(err) if is_process_already_gone(&err) => Ok(()),
            Err(err) => Err(anyhow::Error::from(err)),
        }
    }

    pub fn kill(&self) -> Result<(), anyhow::Error> {
        if let Some(name) = self.tmux_session_name.as_deref() {
            tmux_kill_session(name)?;
        }

        self.kill_pty_child()
    }

    pub fn stop_runtime(&self) -> Result<(), anyhow::Error> {
        // Stop the attached runtime process. For tmux-backed sessions this terminates the
        // client while leaving the tmux session alive.
        self.kill_pty_child()
    }

    fn subscribe(&self) -> broadcast::Receiver<TerminalEvent> {
        self.tx.subscribe()
    }

    fn subscribe_exit(&self) -> watch::Receiver<bool> {
        self.exit_state.subscribe()
    }
}

#[derive(Debug, Deserialize, Default)]
pub struct TerminalStreamQuery {
    pub since: Option<String>,
}

fn parse_seq(raw: &str) -> Option<u64> {
    raw.trim().parse::<u64>().ok()
}

fn parse_last_event_id(headers: &HeaderMap) -> Option<u64> {
    headers
        .get("last-event-id")
        .and_then(|v| v.to_str().ok())
        .and_then(parse_seq)
}

fn build_initial_tail_snapshot(
    chunks: &[(u64, String)],
    max_bytes: usize,
) -> Option<(u64, String)> {
    if max_bytes == 0 {
        return None;
    }

    let last_seq = chunks.last().map(|(seq, _)| *seq)?;
    let mut remaining = max_bytes;
    let mut parts: Vec<&str> = Vec::new();

    for (_, chunk) in chunks.iter().rev() {
        if remaining == 0 {
            break;
        }
        if chunk.is_empty() {
            continue;
        }

        if chunk.len() <= remaining {
            parts.push(chunk.as_str());
            remaining -= chunk.len();
        } else {
            parts.push(truncate_utf8_suffix(chunk, remaining).text);
            remaining = 0;
        }
    }

    if parts.is_empty() {
        return None;
    }

    parts.reverse();
    let mut merged = String::with_capacity(max_bytes.saturating_sub(remaining));
    for part in parts {
        merged.push_str(part);
    }

    Some((last_seq, merged))
}

fn sse_json(payload: serde_json::Value, id: Option<u64>) -> Bytes {
    let mut out = String::new();
    if let Some(id) = id {
        out.push_str("id: ");
        out.push_str(&id.to_string());
        out.push('\n');
    }
    out.push_str("data: ");
    out.push_str(&payload.to_string());
    out.push_str("\n\n");
    Bytes::from(out)
}

fn sse_resync(reason: &str, since: Option<u64>, first_seq: Option<u64>, last_seq: u64) -> Bytes {
    sse_json(
        serde_json::json!({
            "type": "resync",
            "reason": reason,
            "since": since,
            "firstAvailableSeq": first_seq,
            "lastSeq": last_seq,
        }),
        None,
    )
}

#[derive(Debug, Deserialize)]
pub struct TerminalCreateBody {
    pub cwd: Option<String>,
    pub cols: Option<u16>,
    pub rows: Option<u16>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalCreateResponse {
    pub session_id: String,
    pub cols: u16,
    pub rows: u16,
}

#[derive(Debug, Deserialize)]
pub struct TerminalResizeBody {
    pub cols: Option<u16>,
    pub rows: Option<u16>,
}

#[derive(Debug, Serialize)]
pub(crate) struct TerminalSuccessResponse {
    success: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct TerminalResizeResponse {
    success: bool,
    cols: u16,
    rows: u16,
}

pub async fn terminal_create(
    State(state): State<Arc<crate::AppState>>,
    Json(body): Json<TerminalCreateBody>,
) -> ApiResult<Json<TerminalCreateResponse>> {
    let cwd = body
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| AppError::bad_request("cwd is required"))?
        .to_string();

    let cols = body.cols.unwrap_or(80);
    let rows = body.rows.unwrap_or(24);

    match state.terminal.create(cwd, cols, rows).await {
        Ok(resp) => Ok(Json(resp)),
        Err(TerminalError::LimitReached) => Err(AppError::too_many_requests(
            TerminalError::LimitReached.to_string(),
        )),
        Err(TerminalError::InvalidWorkingDirectory) => Err(AppError::bad_request(
            TerminalError::InvalidWorkingDirectory.to_string(),
        )),
        Err(TerminalError::WorkingDirectory(error)) => {
            let diagnostic = agena_failure::diagnostic::format_error_chain_with_context(
                "inspect the terminal working directory",
                &error,
            );
            tracing::warn!(%diagnostic, "terminal creation rejected an unreadable working directory");
            let public = agena_failure::diagnostic::user_message_with_context(&diagnostic, 240);
            Err(AppError::bad_request(if public.is_empty() {
                "The terminal working directory could not be accessed.".to_owned()
            } else {
                public
            }))
        }
        Err(err) => Err(AppError::internal_error(&err)),
    }
}

pub async fn terminal_stream(
    State(state): State<Arc<crate::AppState>>,
    AxumPath(session_id): AxumPath<String>,
    Query(query): Query<TerminalStreamQuery>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let session = state
        .terminal
        .get_async(&session_id)
        .await?
        .ok_or_else(|| AppError::not_found("Terminal session not found"))?;

    *recover_terminal_mutex(&session.last_activity, "session last activity") = Instant::now();
    let resume_since = query
        .since
        .as_deref()
        .and_then(parse_seq)
        .or_else(|| parse_last_event_id(&headers));
    let body = terminal_stream_body(session.history.clone(), session.subscribe(), resume_since);
    let mut resp = Response::new(body);
    *resp.status_mut() = StatusCode::OK;
    let headers = resp.headers_mut();
    headers.insert(
        axum::http::header::CONTENT_TYPE,
        "text/event-stream".parse().unwrap(),
    );
    headers.insert(
        axum::http::header::CACHE_CONTROL,
        "no-cache".parse().unwrap(),
    );
    headers.insert(
        axum::http::header::CONNECTION,
        "keep-alive".parse().unwrap(),
    );
    headers.insert("X-Accel-Buffering", "no".parse().unwrap());
    Ok(resp)
}

fn terminal_stream_body(
    history: Arc<Mutex<TerminalHistory>>,
    mut rx: broadcast::Receiver<TerminalEvent>,
    resume_since: Option<u64>,
) -> Body {
    let snapshot_chunks: Vec<_> = recover_terminal_mutex(&history, "session history")
        .chunks
        .iter()
        .cloned()
        .collect();
    let snapshot_last_seq = snapshot_chunks.last().map_or(0, |(seq, _)| *seq);
    let snapshot_first_seq = snapshot_chunks.first().map(|(seq, _)| *seq);

    let initial_tail_snapshot = if resume_since.is_none() {
        build_initial_tail_snapshot(&snapshot_chunks, TERMINAL_INITIAL_SNAPSHOT_MAX_BYTES)
    } else {
        None
    };

    let replay_from_seq = match (resume_since, snapshot_first_seq) {
        (Some(since), Some(first_seq)) => {
            let wanted = since.saturating_add(1);
            if wanted <= first_seq {
                first_seq
            } else if wanted > snapshot_last_seq {
                snapshot_last_seq.saturating_add(1)
            } else {
                wanted
            }
        }
        (Some(_), None) => snapshot_last_seq.saturating_add(1),
        (None, Some(_)) => snapshot_last_seq.saturating_add(1),
        (None, None) => snapshot_last_seq.saturating_add(1),
    };
    let needs_resync_notice = match (resume_since, snapshot_first_seq) {
        (Some(since), Some(first_seq)) => {
            let wanted = since.saturating_add(1);
            wanted < first_seq && since < snapshot_last_seq
        }
        _ => false,
    };

    let connected = {
        let payload = serde_json::json!({
            "type": "connected",
            "runtime": "rust",
            "ptyBackend": "portable-pty",
            // A client may checkpoint this sequence before sending a command,
            // then resume from precisely this cursor. Without the sequence
            // the initial tail can be mistaken for newly produced output.
            "lastSeq": snapshot_last_seq,
        });
        sse_json(payload, None)
    };

    let start = tokio::time::Instant::now() + TERMINAL_HEARTBEAT;
    let mut ticker = tokio::time::interval_at(start, TERMINAL_HEARTBEAT);

    let stream = async_stream::stream! {
        yield Ok::<Bytes, std::convert::Infallible>(connected);

        if needs_resync_notice {
            yield Ok(sse_resync("history_miss", resume_since, snapshot_first_seq, snapshot_last_seq));
        }

        // For a fresh stream, send a compact tail snapshot in one event so the
        // terminal paints immediately without replaying long historical chunks.
        if let Some((seq, data)) = initial_tail_snapshot.as_ref()
            && !data.is_empty()
        {
            let payload = serde_json::json!({"type": "data", "seq": seq, "data": data});
            yield Ok(sse_json(payload, Some(*seq)));
        }

        // Replay missed output for resumable streams.
        for (seq, chunk) in snapshot_chunks.iter() {
            if *seq < replay_from_seq {
                continue;
            }
            let payload = serde_json::json!({"type": "data", "seq": seq, "data": chunk});
            yield Ok(sse_json(payload, Some(*seq)));
        }

        let mut last_sent_seq = snapshot_last_seq;
        let mut pending_lag = false;
        loop {
            tokio::select! {
                _ = ticker.tick() => {
                    // Use SSE comments for heartbeats.
                    yield Ok(Bytes::from(": heartbeat\n\n"));
                }
                evt = rx.recv() => {
                    match evt {
                        Ok(TerminalEvent::Data { seq, data }) => {
                            // Skip any chunks that were included in the history snapshot.
                            if seq <= last_sent_seq {
                                if seq == last_sent_seq {
                                    pending_lag = false;
                                }
                                continue;
                            }
                            if pending_lag {
                                pending_lag = false;
                                if seq > last_sent_seq.saturating_add(1) {
                                    let (first_seq, last_seq) = {
                                        let history = recover_terminal_mutex(&history, "session history");
                                        (
                                            history.chunks.front().map(|(seq, _)| *seq),
                                            history.chunks.back().map_or(0, |(seq, _)| *seq),
                                        )
                                    };
                                    yield Ok(sse_resync("live_lag", Some(last_sent_seq), first_seq, last_seq));
                                }
                            }
                            last_sent_seq = seq;
                            let payload = serde_json::json!({"type": "data", "seq": seq, "data": data});
                            yield Ok(sse_json(payload, Some(seq)));
                        }
                        Ok(TerminalEvent::Exit { exit_code, signal }) => {
                            if pending_lag {
                                let (first_seq, last_seq) = {
                                    let history = recover_terminal_mutex(&history, "session history");
                                    (
                                        history.chunks.front().map(|(seq, _)| *seq),
                                        history.chunks.back().map_or(0, |(seq, _)| *seq),
                                    )
                                };
                                if last_seq > last_sent_seq {
                                    yield Ok(sse_resync("live_lag", Some(last_sent_seq), first_seq, last_seq));
                                }
                            }
                            let payload = serde_json::json!({
                                "type": "exit",
                                "exitCode": exit_code,
                                "signal": signal,
                            });
                            yield Ok(sse_json(payload, None));
                            break;
                        }
                        Err(broadcast::error::RecvError::Closed) => {
                            if pending_lag {
                                let (first_seq, last_seq) = {
                                    let history = recover_terminal_mutex(&history, "session history");
                                    (
                                        history.chunks.front().map(|(seq, _)| *seq),
                                        history.chunks.back().map_or(0, |(seq, _)| *seq),
                                    )
                                };
                                if last_seq > last_sent_seq {
                                    yield Ok(sse_resync("live_lag", Some(last_sent_seq), first_seq, last_seq));
                                }
                            }
                            break;
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            pending_lag = true;
                        }
                    }
                }
            }
        }
    };

    Body::from_stream(stream)
}

#[cfg(test)]
mod terminal_stream_tests {
    use super::*;
    use futures_util::StreamExt as _;
    use serde_json::json;

    #[test]
    fn pty_reader_decodes_cjk_and_emoji_split_between_reads() {
        let text = format!(
            "{}界{}🙂!",
            "x".repeat(TERMINAL_READ_CHUNK_BYTES - 1),
            "y".repeat(TERMINAL_READ_CHUNK_BYTES - 4),
        );
        let mut bytes = text.as_bytes().to_vec();
        bytes.extend_from_slice(&"🙂".as_bytes()[..2]);

        let mut chunks = Vec::new();
        read_terminal_output(&mut std::io::Cursor::new(bytes), |chunk| chunks.push(chunk)).unwrap();
        assert!(chunks[1].starts_with('界'));
        assert_eq!(chunks[2], "🙂!");
        assert_eq!(chunks[3], "�");
        assert_eq!(chunks.concat(), format!("{text}�"));
    }

    #[tokio::test]
    async fn terminal_stream_reports_live_lag_with_the_retained_history_range() {
        // Hold the subscriber at one event while the broadcast queue overflows.
        let history = Arc::new(Mutex::new(TerminalHistory::default()));
        let (tx, rx) = broadcast::channel(2);
        let mut stream = terminal_stream_body(history.clone(), rx, None).into_data_stream();
        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            sse_json(
                json!({
                    "type": "connected", "runtime": "rust",
                    "ptyBackend": "portable-pty", "lastSeq": 0
                }),
                None
            ),
        );
        let publish = |seq| {
            let data = format!("output {seq}");
            history.lock().unwrap().push(seq, data.clone());
            tx.send(TerminalEvent::Data { seq, data }).unwrap();
        };
        publish(1);
        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            sse_json(
                json!({"type": "data", "seq": 1, "data": "output 1"}),
                Some(1)
            ),
        );
        for seq in 2..=5 {
            publish(seq);
        }
        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            sse_json(
                json!({
                    "type": "resync", "reason": "live_lag", "since": 1,
                    "firstAvailableSeq": 1, "lastSeq": 5
                }),
                None
            ),
        );
        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            sse_json(
                json!({"type": "data", "seq": 4, "data": "output 4"}),
                Some(4)
            ),
        );
    }

    #[tokio::test]
    async fn terminal_stream_ignores_lag_when_dropped_events_were_already_in_snapshot() {
        let history = Arc::new(Mutex::new(TerminalHistory::default()));
        let (tx, rx) = broadcast::channel(2);
        for seq in 1..=4 {
            let data = format!("output {seq}");
            history.lock().unwrap().push(seq, data.clone());
            tx.send(TerminalEvent::Data { seq, data }).unwrap();
        }
        // Subscribe happened before snapshot; 1..=4 are already covered by snapshot.
        let mut stream = terminal_stream_body(history.clone(), rx, None).into_data_stream();
        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            sse_json(
                json!({
                    "type": "connected", "runtime": "rust",
                    "ptyBackend": "portable-pty", "lastSeq": 4
                }),
                None
            ),
        );
        // Initial tail snapshot covers seq 4.
        let initial = stream.next().await.unwrap().unwrap();
        assert!(String::from_utf8_lossy(&initial).contains("\"seq\":4"));

        let data5 = "output 5".to_string();
        history.lock().unwrap().push(5, data5.clone());
        tx.send(TerminalEvent::Data {
            seq: 5,
            data: data5,
        })
        .unwrap();
        assert_eq!(
            stream.next().await.unwrap().unwrap(),
            sse_json(
                json!({"type": "data", "seq": 5, "data": "output 5"}),
                Some(5)
            ),
        );
    }
}

pub async fn terminal_input(
    State(state): State<Arc<crate::AppState>>,
    AxumPath(session_id): AxumPath<String>,
    body: Body,
) -> ApiResult<Json<TerminalSuccessResponse>> {
    let session = state
        .terminal
        .get_async(&session_id)
        .await?
        .ok_or_else(|| AppError::not_found("Terminal session not found"))?;

    const MAX_TERMINAL_INPUT_BYTES: usize = 1024 * 1024;
    let bytes = match axum::body::to_bytes(body, MAX_TERMINAL_INPUT_BYTES).await {
        Ok(bytes) => bytes,
        Err(error) => {
            let diagnostic = agena_failure::diagnostic::format_error_chain_with_context(
                "failed to read terminal input request body",
                &error,
            );
            if body_error_contains_length_limit(&error) {
                tracing::warn!(
                    terminal_session_id = %session_id,
                    max_bytes = MAX_TERMINAL_INPUT_BYTES,
                    %diagnostic,
                    "rejected oversized terminal input"
                );
                return Err(AppError::payload_too_large(format!(
                    "Terminal input exceeds the {MAX_TERMINAL_INPUT_BYTES}-byte limit: {diagnostic}"
                )));
            }
            return Err(AppError::internal(diagnostic));
        }
    };

    session
        .write(bytes)
        .await
        .map_err(|err| AppError::internal(format!("{err:#}")))?;

    Ok(Json(TerminalSuccessResponse { success: true }))
}

pub async fn terminal_resize(
    State(state): State<Arc<crate::AppState>>,
    AxumPath(session_id): AxumPath<String>,
    Json(body): Json<TerminalResizeBody>,
) -> ApiResult<Json<TerminalResizeResponse>> {
    let session = state
        .terminal
        .get_async(&session_id)
        .await?
        .ok_or_else(|| AppError::not_found("Terminal session not found"))?;

    let (Some(cols), Some(rows)) = (body.cols, body.rows) else {
        return Err(AppError::bad_request("cols and rows are required"));
    };

    session
        .resize(cols, rows)
        .await
        .map_err(|err| AppError::internal(format!("{err:#}")))?;
    state.terminal.remember_dimensions(&session_id, cols, rows);

    Ok(Json(TerminalResizeResponse {
        success: true,
        cols,
        rows,
    }))
}

pub async fn terminal_delete(
    State(state): State<Arc<crate::AppState>>,
    AxumPath(session_id): AxumPath<String>,
) -> ApiResult<Json<TerminalSuccessResponse>> {
    match state.terminal.kill_session_async(&session_id).await {
        Ok(()) => Ok(Json(TerminalSuccessResponse { success: true })),
        Err(TerminalError::NotFound) => Err(AppError::not_found("Terminal session not found")),
        Err(err) => Err(AppError::internal_error(&err)),
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TerminalInfoResponse {
    pub session_id: String,
    pub cwd: String,
    pub running: bool,
}

pub async fn terminal_get(
    State(state): State<Arc<crate::AppState>>,
    AxumPath(session_id): AxumPath<String>,
) -> ApiResult<Json<TerminalInfoResponse>> {
    let (cwd, running) = state
        .terminal
        .peek_info_async(&session_id)
        .await?
        .ok_or_else(|| AppError::not_found("Terminal session not found"))?;
    Ok(Json(TerminalInfoResponse {
        session_id,
        cwd,
        running,
    }))
}

pub async fn terminal_start(
    State(state): State<Arc<crate::AppState>>,
    AxumPath(session_id): AxumPath<String>,
) -> ApiResult<Json<TerminalInfoResponse>> {
    let session = state
        .terminal
        .get_async(&session_id)
        .await?
        .ok_or_else(|| AppError::not_found("Terminal session not found"))?;
    Ok(Json(TerminalInfoResponse {
        session_id,
        cwd: session.cwd.clone(),
        running: true,
    }))
}

pub async fn terminal_stop(
    State(state): State<Arc<crate::AppState>>,
    AxumPath(session_id): AxumPath<String>,
) -> ApiResult<Json<TerminalSuccessResponse>> {
    match state.terminal.stop_session_async(&session_id).await {
        Ok(()) => Ok(Json(TerminalSuccessResponse { success: true })),
        Err(TerminalError::NotFound) => Err(AppError::not_found("Terminal session not found")),
        Err(err) => Err(AppError::internal_error(&err)),
    }
}

pub async fn terminal_restart(
    State(state): State<Arc<crate::AppState>>,
    AxumPath(old_session_id): AxumPath<String>,
    Json(body): Json<TerminalCreateBody>,
) -> ApiResult<Json<TerminalCreateResponse>> {
    let cwd = body
        .cwd
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .ok_or_else(|| AppError::bad_request("cwd is required"))?
        .to_string();
    let cols = body.cols.unwrap_or(80);
    let rows = body.rows.unwrap_or(24);

    // A missing replaced-session id is acceptable for an idempotent restart.
    // Every actual stop failure must abort the restart so the server never
    // reports two overlapping terminals as a successful replacement.
    if let Err(error) = state.terminal.kill_session_async(&old_session_id).await
        && !matches!(error, TerminalError::NotFound)
    {
        return Err(AppError::internal_error(&error));
    }

    match state.terminal.create(cwd, cols, rows).await {
        Ok(resp) => Ok(Json(resp)),
        Err(TerminalError::LimitReached) => Err(AppError::too_many_requests(
            TerminalError::LimitReached.to_string(),
        )),
        Err(TerminalError::InvalidWorkingDirectory) => Err(AppError::bad_request(
            TerminalError::InvalidWorkingDirectory.to_string(),
        )),
        Err(TerminalError::WorkingDirectory(error)) => {
            let diagnostic = agena_failure::diagnostic::format_error_chain_with_context(
                "inspect the terminal working directory",
                &error,
            );
            tracing::warn!(%diagnostic, "terminal creation rejected an unreadable working directory");
            let public = agena_failure::diagnostic::user_message_with_context(&diagnostic, 240);
            Err(AppError::bad_request(if public.is_empty() {
                "The terminal working directory could not be accessed.".to_owned()
            } else {
                public
            }))
        }
        Err(err) => Err(AppError::internal_error(&err)),
    }
}

fn is_process_already_gone(err: &std::io::Error) -> bool {
    if err.kind() == std::io::ErrorKind::NotFound {
        return true;
    }
    #[cfg(unix)]
    if err.raw_os_error() == Some(3) {
        return true;
    }
    false
}
