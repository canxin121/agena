//! Runtime background process registry.
//!
//! A background process runs a long-lived shell command and captures every
//! stdout/stderr line as a numbered event. The shell tools use this registry
//! to launch, watch, read, and stop background processes.
//!
//! Captured events live in a ring buffer (default 1000 lines) so the model can
//! walk forward through history without losing recent activity. Lines that get
//! evicted are counted in `dropped_lines` so the model knows it missed
//! something. A [`MonitorListener`] receives start/finish transitions and
//! selected events as they arrive. The runtime coalesces watched command events
//! into bounded system_notification batches. Ordinary jobs notify only on
//! completion. The ring buffer retains diagnostic output even
//! when an event is excluded from notifications.
//!
//! # Concurrency model
//!
//! The process runner, pipe readers, timeout, cancellation,
//! and child wait all run on the caller's Tokio runtime. The registry also has
//! synchronous readers for non-async consumers; those reads sleep on a condition
//! variable and async callers isolate them with `spawn_blocking`.

use portable_atomic::AtomicU64;
use std::collections::{HashMap, VecDeque};
use std::process::Stdio;
use std::sync::{Arc, Condvar, Mutex, atomic::Ordering};
use std::time::{Duration, Instant};

use chrono::Utc;
use futures_util::FutureExt as _;
use regex::Regex;
use thiserror::Error;
use tokio::process::Command;
use tokio::runtime::Handle;
use uuid::Uuid;

use crate::part::{ShellMonitorPatternKind, ShellWatchNotifications, ShellWatchPolicy};
use crate::process_output::{
    OutputCursor, render_notification_tail, select_events, select_tail_events, text_budget,
};
use agena_domain::text::Utf8StreamDecoder;
use agena_domain::{ProcessEvent, ProcessStatus, ProcessStream, ProcessSummary};
use agena_process::ManagedChild;
#[path = "monitor/watch.rs"]
mod watch;
use watch::{OutputMatcher, WatchState};

const DEFAULT_BUFFER_LINES: usize = 1_000;
const MAX_BUFFER_LINES: usize = 10_000;
const MAX_BUFFER_BYTES: usize = 1024 * 1024;
const DEFAULT_TIMEOUT_MS: u64 = 300_000;
const MAX_TIMEOUT_MS: u64 = 86_400_000;
const DEFAULT_READ_LIMIT: usize = 200;
const MAX_READ_LIMIT: usize = 2_000;
const MAX_WAIT_MS: u64 = 60_000;
const READER_LINE_BYTE_CAP: usize = 64 * 1024;

#[derive(Debug, Error)]
/// Error from the process monitor.
pub enum MonitorError {
    #[error("background process '{0}' not found")]
    NotFound(String),
    #[error("invalid background process input: {0}")]
    Invalid(String),
    #[error("invalid include_pattern: {0}")]
    InvalidPattern(#[from] regex::Error),
    #[error("background process registry not attached to a tokio runtime")]
    RuntimeMissing,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Parameters for starting a monitored process.
pub struct StartParams {
    pub output: Option<crate::tool::ToolOutputStreams>,
    /// Trusted argv overrides the display command without another outer shell.
    pub argv: Option<Vec<String>>,
    /// Trusted workspace/session identity. None is host-only and invisible to AI tools.
    pub owner: Option<crate::TerminalOwner>,
    /// Stable id reserved by the durable background-operation coordinator.
    /// Callers outside a session launch may omit it and receive a UUID-based
    /// id. Reusing a reserved id is idempotent and returns the existing
    /// monitor instead of spawning a duplicate side effect.
    pub process_id: Option<String>,
    /// Shell command to run.
    pub command: String,
    pub description: String,
    pub workdir: std::path::PathBuf,
    pub timeout_ms: Option<u64>,
    pub persistent: bool,
    pub monitored: bool,
    pub watch: Option<ShellWatchPolicy>,
    pub include_pattern: Option<String>,
    pub success_pattern: Option<String>,
    pub failure_pattern: Option<String>,
    pub quiet_period_ms: Option<u64>,
    pub max_buffered_lines: Option<u32>,
    pub capture_stderr: bool,
    pub env: HashMap<String, String>,
}

#[derive(Debug, Clone)]
/// Parameters for reading process output.
pub struct ReadParams {
    pub monitor_id: String,
    pub since_seq: u64,
    pub limit: Option<u32>,
    pub wait_ms: u64,
}

/// Model-facing bounded read; explicit cursors replay, omitted cursors consume.
#[derive(Debug, Clone, Default)]
pub struct ProcessReadOptions {
    pub since_seq: Option<u64>,
    pub event_offset: u32,
    pub limit: Option<u32>,
    pub wait_ms: u64,
    pub max_output_bytes: Option<u32>,
}

/// Outcome of a `read` action.
#[derive(Debug, Clone)]
pub struct MonitorRead {
    pub monitor_id: String,
    pub output_resource: Option<agena_domain::ContentRef>,
    pub status: ProcessStatus,
    pub ready: bool,
    pub events: Vec<ProcessEvent>,
    pub last_seq: u64,
    pub next_event_offset: u32,
    pub has_more: bool,
    pub dropped_lines: u64,
    pub exit_code: Option<i32>,
    pub completion_reason: Option<String>,
}

/// Reason a `shell.wait` call resumed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShellWakeReason {
    Exited,
    Timeout,
    UserInput,
}

impl ShellWakeReason {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Exited => "exited",
            Self::Timeout => "timeout",
            Self::UserInput => "user_input",
        }
    }
}

/// Snapshot returned when `shell.wait` resumes on a background process.
#[derive(Debug, Clone)]
pub struct MonitorWaitSnapshot {
    pub read: MonitorRead,
    pub wake_reason: ShellWakeReason,
    pub waited_ms: u64,
    pub elapsed_ms: u64,
    pub idle_ms: u64,
    pub omitted_events: usize,
    pub total_unread_events: usize,
    pub recovery_since_seq: Option<u64>,
    pub recovery_event_offset: u32,
    pub watch_split_records: u64,
}

/// Active waiter registration for a background process.
///
/// While alive, suppresses duplicate asynchronous `system_notification`
/// completion delivery if the process finishes and this waiter delivers the
/// terminal result directly to the caller. If dropped without delivering a
/// terminal result (for example on tool cancellation), replays the suppressed
/// completion notification once no waiters remain.
pub struct MonitorWaitHandle {
    state: Arc<MonitorState>,
    finished_rx: tokio::sync::watch::Receiver<bool>,
    delivered_terminal: bool,
}

impl std::fmt::Debug for MonitorWaitHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MonitorWaitHandle")
            .field("monitor_id", &self.state.monitor_id)
            .field("delivered_terminal", &self.delivered_terminal)
            .finish()
    }
}

impl MonitorWaitHandle {
    /// Wait asynchronously until the process reaches a terminal state.
    pub async fn wait_exited(&mut self) {
        let _ = self.finished_rx.wait_for(|done| *done).await;
    }

    /// Collect the current status and bounded tail of unread events, advancing
    /// the automatic cursor to the latest sequence.
    pub fn collect_snapshot(
        &mut self,
        requested_wake: ShellWakeReason,
        max_output_bytes: Option<u32>,
        waited_ms: u64,
    ) -> MonitorWaitSnapshot {
        let mut inner = self
            .state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let global_last = self.state.last_seq.load(Ordering::Acquire);
        let slice = select_tail_events(
            inner.buffer.iter(),
            inner.cursor,
            global_last,
            text_budget(max_output_bytes, false),
            true,
        );
        inner.cursor = slice.cursor;
        let status = inner.status;
        let exit_code = inner.exit_code;
        let completion_reason = inner.completion_reason.clone();
        let ended_at_ms = inner.ended_at_ms;
        if status != ProcessStatus::Running {
            inner.completion_delivered = true;
            self.delivered_terminal = true;
        }
        drop(inner);

        let now_ms = Utc::now().timestamp_millis();
        let elapsed_ms = ended_at_ms
            .unwrap_or(now_ms)
            .saturating_sub(self.state.started_at_ms)
            .max(0) as u64;
        let idle_ms = self
            .state
            .last_activity
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .elapsed()
            .as_millis() as u64;
        let wake_reason = if status != ProcessStatus::Running {
            ShellWakeReason::Exited
        } else {
            requested_wake
        };
        let (ready, watch_split_records) = {
            let watch = self
                .state
                .watch
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            (watch.ready, watch.split_records)
        };
        MonitorWaitSnapshot {
            read: MonitorRead {
                monitor_id: self.state.monitor_id.clone(),
                output_resource: self
                    .state
                    .launch
                    .output
                    .as_ref()
                    .map(crate::tool::ToolOutputStreams::reference),
                status,
                ready,
                events: slice.events,
                last_seq: slice.cursor.seq,
                next_event_offset: slice.cursor.offset,
                has_more: false,
                dropped_lines: self.state.dropped_lines.load(Ordering::Acquire),
                exit_code,
                completion_reason,
            },
            wake_reason,
            waited_ms,
            elapsed_ms,
            idle_ms,
            omitted_events: slice.omitted_events,
            total_unread_events: slice.total_unread_events,
            recovery_since_seq: slice.recovery_cursor.map(|cursor| cursor.seq),
            recovery_event_offset: slice.recovery_cursor.map_or(0, |cursor| cursor.offset),
            watch_split_records,
        }
    }
}

impl Drop for MonitorWaitHandle {
    fn drop(&mut self) {
        let replay_summary = {
            let mut inner = self
                .state
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.active_waiters = inner.active_waiters.saturating_sub(1);
            if inner.active_waiters == 0
                && inner.status != ProcessStatus::Running
                && inner.completion_suppressed
                && !inner.completion_delivered
            {
                inner.completion_suppressed = false;
                true
            } else {
                false
            }
        };
        if replay_summary && let Some(listener) = self.state.listener.as_ref() {
            listener.on_finished_with_notification(&self.state.snapshot(), true);
        }
    }
}

/// Outcome of a `start` action.
#[derive(Debug, Clone)]
pub struct MonitorStart {
    pub summary: ProcessSummary,
    /// The launch identity already existed. Cancelling a replay only cancels
    /// its wait; it must not terminate the original caller's background job.
    pub reused: bool,
}

/// Observer hook called when a background process starts, emits an event, or
/// reaches a terminal state. Lets the runtime surface shell processes through
/// the unified background-activity registry — and forward each captured event
/// to the transcript as a `system_notification` part — without coupling the
/// monitor to the storage layer. Everything-is-a-part: the durable truth is
/// the parts the listener projects; the ring buffer here is only the live
/// projection.
#[allow(unused_variables)]
pub trait MonitorListener: Send + Sync + std::fmt::Debug {
    fn on_started(&self, summary: &ProcessSummary) {}
    /// Replacing/removing a watch invalidates queued notifications from the
    /// old policy, while leaving the process's completion route intact.
    fn on_watch_changed(&self, summary: &ProcessSummary) {
        self.on_started(summary);
    }
    /// Called for every captured event (`include_pattern`-filtered), with the
    /// monitor's live summary for correlation. The runtime's activity bridge
    /// forwards these as per-event `system_notification` parts.
    fn on_event(&self, event: &ProcessEvent, summary: &ProcessSummary) {}
    fn on_finished(&self, summary: &ProcessSummary) {}
    /// Called when a process reaches a terminal state. `notify` is false when
    /// an active `shell.wait` suppressed duplicate asynchronous session
    /// notification delivery; activity registries still observe the transition.
    fn on_finished_with_notification(&self, summary: &ProcessSummary, notify: bool) {
        let _ = notify;
        self.on_finished(summary);
    }
}

#[derive(Debug, Clone)]
pub struct MonitorStopOutcome {
    pub summary: ProcessSummary,
}

/// Trait so callers (and tests) can swap implementations.
pub trait MonitorService: Send + Sync + std::fmt::Debug {
    /// Native terminal sessions share this service's lifetime and observer.
    fn terminals(&self) -> Option<&crate::TerminalRegistry> {
        None
    }
    /// Unscoped methods are for trusted runtime administration, never model input.
    fn is_owned(&self, _id: &str, _owner: &crate::TerminalOwner) -> bool {
        false
    }
    fn stop_session(&self, _session: i64) {}
    fn shutdown(&self) {}
    fn start(&self, params: StartParams) -> Result<MonitorStart, MonitorError>;
    /// Called only on a blocking worker. Return after actual process creation,
    /// not merely after scheduling its Tokio runner.
    fn start_confirmed(
        &self,
        _params: StartParams,
        _cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<MonitorStart, MonitorError> {
        Err(MonitorError::Invalid(
            "confirmed background launches are unavailable".into(),
        ))
    }
    fn list(&self) -> Vec<ProcessSummary>;
    fn list_session(&self, session_id: i64) -> Vec<ProcessSummary> {
        self.list()
            .into_iter()
            .filter(|item| item.owner_session_id == Some(session_id))
            .collect()
    }
    fn summary(&self, id: &str) -> Option<ProcessSummary> {
        self.list()
            .into_iter()
            .find(|process| process.process_id == id)
    }
    fn configure_watch(
        &self,
        _id: &str,
        _policy: Option<ShellWatchPolicy>,
        _since_seq: Option<u64>,
    ) -> Result<ProcessSummary, MonitorError> {
        Err(MonitorError::Invalid(
            "watch configuration is unavailable for this process".into(),
        ))
    }
    fn read_output_cancellable(
        &self,
        id: &str,
        options: ProcessReadOptions,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<MonitorRead, MonitorError> {
        crate::process_output::validate_cursor(options.since_seq, options.event_offset)?;
        let mut read = self.read_cancellable(
            ReadParams {
                monitor_id: id.into(),
                since_seq: options.since_seq.unwrap_or(0),
                limit: options.limit,
                wait_ms: options.wait_ms,
            },
            cancel,
        )?;
        let slice = select_events(
            read.events.iter(),
            OutputCursor {
                seq: options.since_seq.unwrap_or(0),
                offset: options.event_offset,
            },
            read.last_seq,
            MAX_READ_LIMIT,
            text_budget(options.max_output_bytes, false),
            true,
            options.since_seq.is_some(),
            crate::process_output::OutputSelection::Resumable,
        )?;
        read.events = slice.events;
        read.last_seq = slice.cursor.seq;
        read.next_event_offset = slice.cursor.offset;
        read.has_more |= slice.has_more;
        Ok(read)
    }
    fn read(&self, params: ReadParams) -> Result<MonitorRead, MonitorError>;
    fn read_cancellable(
        &self,
        mut params: ReadParams,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<MonitorRead, MonitorError> {
        let deadline = Instant::now() + Duration::from_millis(params.wait_ms.min(30_000));
        loop {
            if cancel.is_cancelled() {
                return Err(MonitorError::Invalid("shell log read cancelled".into()));
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            params.wait_ms = remaining.as_millis().min(50) as u64;
            let read = self.read(params.clone())?;
            if !read.events.is_empty()
                || read.status != ProcessStatus::Running
                || Instant::now() >= deadline
            {
                return Ok(read);
            }
        }
    }
    fn wait_handle(&self, _id: &str) -> Result<MonitorWaitHandle, MonitorError> {
        Err(MonitorError::Invalid(
            "async process wait is unavailable in this runtime".into(),
        ))
    }
    fn recent_output_tail(&self, _id: &str, _max_bytes: usize) -> Option<String> {
        None
    }
    fn stop(&self, monitor_id: &str) -> Result<MonitorStopOutcome, MonitorError>;
}

#[derive(Debug)]
struct MonitorState {
    owner: Option<crate::TerminalOwner>,
    launch: StartParams,
    monitor_id: String,
    started_at_ms: i64,
    watch: Mutex<WatchState>,
    watch_changed: tokio::sync::Notify,
    interaction: Mutex<()>,
    last_activity: Mutex<Instant>,
    capacity: usize,
    /// Latest assigned seq (0 means no events yet).
    last_seq: AtomicU64,
    notification_seq: AtomicU64,
    notification_delivery: Mutex<()>,
    /// Cumulative count of evicted lines.
    dropped_lines: AtomicU64,
    inner: Mutex<MonitorInner>,
    changed: Condvar,
    finished_tx: tokio::sync::watch::Sender<bool>,
    /// Optional observer notified on start/finish transitions.
    listener: Option<Arc<dyn MonitorListener>>,
}

#[derive(Debug)]
struct MonitorInner {
    spawned: bool,
    ending: bool,
    active_waiters: usize,
    completion_suppressed: bool,
    completion_delivered: bool,
    cursor: OutputCursor,
    buffer: VecDeque<ProcessEvent>,
    buffered_bytes: usize,
    status: ProcessStatus,
    exit_code: Option<i32>,
    ended_at_ms: Option<i64>,
    completion_reason: Option<String>,
    abort: Option<tokio::sync::oneshot::Sender<()>>,
    worker: Option<tokio::task::AbortHandle>,
}

impl MonitorState {
    fn snapshot(&self) -> ProcessSummary {
        let inner = self.inner.lock().unwrap();
        let (monitored, ready) = {
            let watch = self.watch.lock().unwrap();
            (watch.policy.is_some(), watch.ready)
        };
        ProcessSummary {
            process_id: self.monitor_id.clone(),
            output_resource: self
                .launch
                .output
                .as_ref()
                .map(crate::tool::ToolOutputStreams::reference),
            tty: false,
            websocket: false,
            command: self.launch.command.clone(),
            description: self.launch.description.clone(),
            status: inner.status,
            background: true,
            monitored,
            ready,
            started_at_ms: self.started_at_ms,
            ended_at_ms: inner.ended_at_ms,
            buffered_lines: inner.buffer.len() as u32,
            last_seq: self.last_seq.load(Ordering::Acquire),
            dropped_lines: self.dropped_lines.load(Ordering::Acquire),
            exit_code: inner.exit_code,
            completion_reason: inner.completion_reason.clone(),
            owner_session_id: self.owner.as_ref().and_then(|owner| owner.session_id),
        }
    }
}

#[derive(Debug)]
/// Registry of monitored processes.
pub struct MonitorRegistry {
    terminals: crate::TerminalRegistry,
    handle: Option<Handle>,
    monitors: Mutex<HashMap<String, Arc<MonitorState>>>,
    closed: std::sync::atomic::AtomicBool,
    listener: Option<Arc<dyn MonitorListener>>,
}

impl Default for MonitorRegistry {
    fn default() -> Self {
        Self {
            handle: Handle::try_current().ok(),
            terminals: crate::TerminalRegistry::default(),
            monitors: Mutex::new(HashMap::new()),
            closed: std::sync::atomic::AtomicBool::new(false),
            listener: None,
        }
    }
}

impl MonitorRegistry {
    pub fn from_handle(handle: Handle) -> Self {
        Self {
            terminals: crate::TerminalRegistry::from_handle(handle.clone()),
            handle: Some(handle),
            monitors: Mutex::new(HashMap::new()),
            closed: std::sync::atomic::AtomicBool::new(false),
            listener: None,
        }
    }

    /// Attach an observer notified when processes start or finish. Only one
    /// listener is supported per registry; later calls replace the previous
    /// one.
    pub fn with_monitor_listener(mut self, listener: Arc<dyn MonitorListener>) -> Self {
        self.terminals.set_listener(Arc::clone(&listener));
        self.listener = Some(listener);
        self
    }

    fn require_handle(&self) -> Result<Handle, MonitorError> {
        self.handle.clone().ok_or(MonitorError::RuntimeMissing)
    }

    fn lookup(&self, monitor_id: &str) -> Option<Arc<MonitorState>> {
        self.monitors.lock().unwrap().get(monitor_id).cloned()
    }
}

/// Build the registry that `ToolExecutor::new` installs by default. Returns
/// `None` when no tokio runtime is reachable from the current thread (so
/// non-async test scaffolding stays usable — callers can attach a registry
/// later via `with_monitor_registry`).
pub fn default_monitor_registry() -> Option<Arc<dyn MonitorService>> {
    Handle::try_current()
        .ok()
        .map(|handle| Arc::new(MonitorRegistry::from_handle(handle)) as Arc<dyn MonitorService>)
}

impl MonitorService for MonitorRegistry {
    fn summary(&self, id: &str) -> Option<ProcessSummary> {
        self.terminals
            .summary(id)
            .or_else(|| self.lookup(id).map(|state| state.snapshot()))
    }

    fn list_session(&self, session_id: i64) -> Vec<ProcessSummary> {
        let mut rows: Vec<_> = self
            .monitors
            .lock()
            .unwrap()
            .values()
            .filter(|state| {
                state.owner.as_ref().and_then(|owner| owner.session_id) == Some(session_id)
            })
            .map(|state| state.snapshot())
            .collect();
        rows.extend(self.terminals.list_session(session_id));
        rows.sort_by(|a, b| {
            b.started_at_ms
                .cmp(&a.started_at_ms)
                .then_with(|| a.process_id.cmp(&b.process_id))
        });
        rows
    }

    fn terminals(&self) -> Option<&crate::TerminalRegistry> {
        Some(&self.terminals)
    }
    fn is_owned(&self, id: &str, owner: &crate::TerminalOwner) -> bool {
        if self.terminals.contains(id) {
            return self.terminals.is_owned(id, owner);
        }
        self.lookup(id)
            .is_some_and(|state| state.owner.as_ref() == Some(owner))
    }
    fn stop_session(&self, session: i64) {
        self.terminals.stop_session(session);
        let states: Vec<_> = self
            .monitors
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .values()
            .filter(|state| {
                state
                    .owner
                    .as_ref()
                    .is_some_and(|owner| owner.session_id == Some(session))
            })
            .cloned()
            .collect();
        for state in states {
            request_abort(&state);
        }
    }
    fn shutdown(&self) {
        self.terminals.shutdown();
        let states = {
            let monitors = self
                .monitors
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            self.closed.store(true, Ordering::Release);
            monitors.values().cloned().collect::<Vec<_>>()
        };
        for state in states {
            request_abort(&state);
        }
    }
    fn start(&self, params: StartParams) -> Result<MonitorStart, MonitorError> {
        if params.command.trim().is_empty() {
            return Err(MonitorError::Invalid("a shell command is required".into()));
        }
        let timeout_ms = params
            .timeout_ms
            .unwrap_or(DEFAULT_TIMEOUT_MS)
            .min(MAX_TIMEOUT_MS);
        if !params.persistent && timeout_ms == 0 {
            return Err(MonitorError::Invalid(
                "non-persistent monitors must have timeout_ms > 0".into(),
            ));
        }
        let capacity = params
            .max_buffered_lines
            .map(|n| (n as usize).clamp(1, MAX_BUFFER_LINES))
            .unwrap_or(DEFAULT_BUFFER_LINES);
        let policy = params.watch.clone().or_else(|| {
            params.monitored.then(|| ShellWatchPolicy {
                include_pattern: params.include_pattern.clone(),
                success_pattern: params.success_pattern.clone(),
                failure_pattern: params.failure_pattern.clone(),
                quiet_period_ms: params.quiet_period_ms,
                ..Default::default()
            })
        });
        let watch = WatchState::compile(policy, 0)?;

        let handle = self.require_handle()?;
        let (abort_tx, abort_rx) = tokio::sync::oneshot::channel::<()>();
        let (finished_tx, _finished_rx) = tokio::sync::watch::channel(false);

        let started_at_ms = Utc::now().timestamp_millis();
        let process_id = params
            .process_id
            .clone()
            .unwrap_or_else(|| format!("proc_{}", Uuid::new_v4().simple()));
        if process_id.trim().is_empty() {
            return Err(MonitorError::Invalid(
                "reserved background process id must not be empty".into(),
            ));
        }
        let state = Arc::new(MonitorState {
            owner: params.owner.clone(),
            launch: params.clone(),
            monitor_id: process_id,
            started_at_ms,
            watch: Mutex::new(watch),
            watch_changed: tokio::sync::Notify::new(),
            interaction: Mutex::new(()),
            last_activity: Mutex::new(Instant::now()),
            capacity,
            last_seq: AtomicU64::new(0),
            notification_seq: AtomicU64::new(0),
            notification_delivery: Mutex::new(()),
            dropped_lines: AtomicU64::new(0),
            inner: Mutex::new(MonitorInner {
                spawned: false,
                ending: false,
                active_waiters: 0,
                completion_suppressed: false,
                completion_delivered: false,
                cursor: OutputCursor::default(),
                buffer: VecDeque::with_capacity(capacity.min(256)),
                buffered_bytes: 0,
                status: ProcessStatus::Running,
                exit_code: None,
                ended_at_ms: None,
                completion_reason: None,
                abort: Some(abort_tx),
                worker: None,
            }),
            changed: Condvar::new(),
            finished_tx,
            listener: self.listener.clone(),
        });

        // Reserve the identity before the worker can emit either an event or
        // completion. This closes the old fast-process race where callbacks
        // arrived before the registry (and therefore the durable coordinator)
        // could resolve their owner. A replay with the same durable id is a
        // no-op rather than a second process.
        {
            let mut monitors = self.monitors.lock().unwrap();
            if self.closed.load(Ordering::Acquire) {
                return Err(MonitorError::Invalid(
                    "process registry is shut down".into(),
                ));
            }
            if let Some(existing) = monitors.get(&state.monitor_id) {
                if existing.owner != params.owner {
                    return Err(MonitorError::NotFound(state.monitor_id.clone()));
                }
                if existing.launch != params {
                    return Err(MonitorError::Invalid(
                        "process id already belongs to a different launch; do not reuse it".into(),
                    ));
                }
                return Ok(MonitorStart {
                    summary: existing.snapshot(),
                    reused: true,
                });
            }
            if monitors
                .values()
                .filter(|state| state.snapshot().status == ProcessStatus::Running)
                .count()
                >= 64
            {
                return Err(MonitorError::Invalid(
                    "at most 64 ordinary background processes may run concurrently".into(),
                ));
            }
            if monitors.len() >= 256 {
                let candidate = monitors
                    .iter()
                    .filter(|(_, state)| state.snapshot().status != ProcessStatus::Running)
                    .min_by_key(|(_, state)| state.started_at_ms)
                    .map(|(id, _)| id.clone());
                if let Some(id) = candidate {
                    monitors.remove(&id);
                }
            }
            if let Some(output) = &params.output {
                output
                    .register_external_launch()
                    .map_err(|error| MonitorError::Invalid(error.to_string()))?;
            }
            monitors.insert(state.monitor_id.clone(), Arc::clone(&state));
        }
        let summary = state.snapshot();
        if let Some(listener) = &self.listener {
            listener.on_started(&summary);
        }

        let runner_state = Arc::clone(&state);
        let supervisor_state = Arc::clone(&state);
        let worker = handle.spawn(async move {
            supervise_runner(
                supervisor_state,
                run_monitor(
                    runner_state,
                    params.argv,
                    params.command,
                    params.workdir,
                    params.env,
                    params.capture_stderr,
                    params.persistent,
                    timeout_ms,
                    abort_rx,
                ),
            )
            .await;
        });
        {
            let mut inner = state.inner.lock().unwrap();
            if inner.status == ProcessStatus::Running {
                inner.worker = Some(worker.abort_handle());
            }
        }

        Ok(MonitorStart {
            summary,
            reused: false,
        })
    }

    fn list(&self) -> Vec<ProcessSummary> {
        let guard = self.monitors.lock().unwrap();
        let mut out: Vec<ProcessSummary> = guard.values().map(|s| s.snapshot()).collect();
        out.extend(self.terminals.list());
        out.sort_by_key(|summary| summary.started_at_ms);
        out
    }

    fn configure_watch(
        &self,
        id: &str,
        policy: Option<ShellWatchPolicy>,
        since_seq: Option<u64>,
    ) -> Result<ProcessSummary, MonitorError> {
        let state = self
            .lookup(id)
            .ok_or_else(|| MonitorError::NotFound(id.into()))?;
        // Compile before touching live state: invalid updates leave the old
        // policy intact. No global registry lock spans compilation or replay.
        let mut next = WatchState::compile(policy, 0)?;
        let delivery = state.notification_delivery.lock().unwrap();
        let retained = {
            let inner = state.inner.lock().unwrap();
            if inner.status != ProcessStatus::Running || inner.ending {
                return Err(MonitorError::Invalid(
                    "process has ended or begun termination; read its output instead of configuring a watch".into(),
                ));
            }
            let latest = state.last_seq.load(Ordering::Acquire);
            if since_seq.is_some_and(|seq| seq > latest) {
                return Err(MonitorError::Invalid(
                    "watch replay cursor is ahead of this process".into(),
                ));
            }
            let mut watch = state.watch.lock().unwrap();
            // Repeated attachment with the same configuration is a no-op;
            // it cannot reset once-only notifications or readiness.
            if watch.policy == next.policy {
                drop(watch);
                drop(inner);
                return Ok(state.snapshot());
            }
            next.revision = watch.revision.wrapping_add(1);
            next.since_seq = since_seq.unwrap_or(latest);
            next.configured_at = Instant::now();
            *watch = next;
            since_seq
                .map(|_| inner.buffer.iter().cloned().collect::<Vec<_>>())
                .unwrap_or_default()
        };
        state.watch_changed.notify_waiters();
        if let Some(listener) = &state.listener {
            listener.on_watch_changed(&state.snapshot());
        }
        drop(delivery);
        let matcher = || {
            if retained.first().is_some_and(|event| event.seq > 1) {
                OutputMatcher::after_replay_gap()
            } else {
                OutputMatcher::default()
            }
        };
        let mut stdout = matcher();
        let mut stderr = matcher();
        for event in retained.iter().filter(|event| event.chunk) {
            match event.stream {
                ProcessStream::Stdout => stdout.push(&state, event),
                ProcessStream::Stderr => stderr.push(&state, event),
            }
        }
        Ok(state.snapshot())
    }

    fn wait_handle(&self, id: &str) -> Result<MonitorWaitHandle, MonitorError> {
        let state = self
            .lookup(id)
            .ok_or_else(|| MonitorError::NotFound(id.into()))?;
        let finished_rx = {
            let mut inner = state
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner.active_waiters = inner.active_waiters.saturating_add(1);
            state.finished_tx.subscribe()
        };
        Ok(MonitorWaitHandle {
            state,
            finished_rx,
            delivered_terminal: false,
        })
    }

    fn recent_output_tail(&self, id: &str, max_bytes: usize) -> Option<String> {
        let state = self.lookup(id)?;
        let inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        render_notification_tail(inner.buffer.iter(), max_bytes)
    }

    fn read_output_cancellable(
        &self,
        id: &str,
        options: ProcessReadOptions,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<MonitorRead, MonitorError> {
        crate::process_output::validate_cursor(options.since_seq, options.event_offset)?;
        let state = self
            .lookup(id)
            .ok_or_else(|| MonitorError::NotFound(id.into()))?;
        // Only one consuming read per process; explicit replay uses the same
        // lock so cursor validation and consumption are a single operation.
        let _interaction = crate::terminal::call::interaction(&state.interaction, cancel)?;
        let mut inner = state.inner.lock().unwrap();
        let cursor = options
            .since_seq
            .map(|seq| OutputCursor {
                seq,
                offset: options.event_offset,
            })
            .unwrap_or(inner.cursor);
        if cursor.seq > state.last_seq.load(Ordering::Acquire) {
            return Err(MonitorError::Invalid(
                "output cursor is ahead of this process".into(),
            ));
        }
        let deadline = Instant::now() + Duration::from_millis(options.wait_ms.min(30_000));
        loop {
            if cancel.is_cancelled() {
                return Err(MonitorError::Invalid("shell output read cancelled".into()));
            }
            if state.last_seq.load(Ordering::Acquire) > cursor.seq
                || inner.status != ProcessStatus::Running
                || Instant::now() >= deadline
            {
                break;
            }
            let remaining = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(50));
            inner = state
                .changed
                .wait_timeout(inner, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        let slice = select_events(
            inner.buffer.iter(),
            cursor,
            state.last_seq.load(Ordering::Acquire),
            options
                .limit
                .unwrap_or(DEFAULT_READ_LIMIT as u32)
                .clamp(1, MAX_READ_LIMIT as u32) as usize,
            text_budget(options.max_output_bytes, false),
            true,
            options.since_seq.is_some(),
            crate::process_output::OutputSelection::Resumable,
        )?;
        if options.since_seq.is_none() {
            inner.cursor = slice.cursor;
        }
        Ok(MonitorRead {
            monitor_id: id.into(),
            output_resource: state
                .launch
                .output
                .as_ref()
                .map(crate::tool::ToolOutputStreams::reference),
            status: inner.status,
            ready: state.watch.lock().unwrap().ready,
            events: slice.events,
            last_seq: slice.cursor.seq,
            next_event_offset: slice.cursor.offset,
            has_more: slice.has_more,
            dropped_lines: state.dropped_lines.load(Ordering::Acquire),
            exit_code: inner.exit_code,
            completion_reason: inner.completion_reason.clone(),
        })
    }

    fn start_confirmed(
        &self,
        params: StartParams,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<MonitorStart, MonitorError> {
        if cancel.is_cancelled() {
            return Err(MonitorError::Invalid("background launch cancelled".into()));
        }
        let started = self.start(params)?;
        let state = self
            .lookup(&started.summary.process_id)
            .ok_or_else(|| MonitorError::NotFound(started.summary.process_id.clone()))?;
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        loop {
            if cancel.is_cancelled() || Instant::now() >= deadline {
                drop(inner);
                if !started.reused {
                    self.stop(&state.monitor_id)?;
                }
                return Err(MonitorError::Invalid(
                    "background launch cancelled or startup confirmation timed out".into(),
                ));
            }
            if inner.spawned {
                drop(inner);
                return Ok(MonitorStart {
                    summary: state.snapshot(),
                    reused: started.reused,
                });
            }
            if inner.status != ProcessStatus::Running {
                return Err(MonitorError::Invalid(
                    inner
                        .completion_reason
                        .clone()
                        .unwrap_or_else(|| "background process failed to start".into()),
                ));
            }
            inner = state
                .changed
                .wait_timeout(inner, Duration::from_millis(50))
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }

    fn read(&self, params: ReadParams) -> Result<MonitorRead, MonitorError> {
        if self.terminals.contains(&params.monitor_id) {
            let read = self.terminals.read_unscoped(
                &params.monitor_id,
                params.since_seq,
                params.wait_ms.min(30_000),
                params.limit,
            )?;
            return Ok(MonitorRead {
                output_resource: read.summary.output_resource,
                monitor_id: read.summary.process_id,
                status: read.summary.status,
                ready: read.summary.ready,
                events: read.events,
                last_seq: read.last_seq,
                next_event_offset: read.next_event_offset,
                has_more: read.has_more,
                dropped_lines: read.summary.dropped_lines,
                exit_code: read.summary.exit_code,
                completion_reason: read.summary.completion_reason,
            });
        }

        let state = self
            .lookup(&params.monitor_id)
            .ok_or_else(|| MonitorError::NotFound(params.monitor_id.clone()))?;
        if params.since_seq > state.last_seq.load(Ordering::Acquire) {
            return Err(MonitorError::Invalid(
                "output cursor is ahead of this background job".into(),
            ));
        }
        let limit = params
            .limit
            .map(|n| (n as usize).clamp(1, MAX_READ_LIMIT))
            .unwrap_or(DEFAULT_READ_LIMIT);
        let wait_ms = params.wait_ms.min(MAX_WAIT_MS);
        let deadline = Instant::now() + Duration::from_millis(wait_ms);
        let mut inner = state.inner.lock().unwrap();
        loop {
            let read = collect_events_locked(&state, &inner, params.since_seq, limit);
            if !read.events.is_empty() || wait_ms == 0 || read.status != ProcessStatus::Running {
                return Ok(read);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Ok(read);
            }
            let (next_inner, timeout) = state
                .changed
                .wait_timeout(inner, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner = next_inner;
            if timeout.timed_out() {
                return Ok(collect_events_locked(
                    &state,
                    &inner,
                    params.since_seq,
                    limit,
                ));
            }
        }
    }

    fn stop(&self, monitor_id: &str) -> Result<MonitorStopOutcome, MonitorError> {
        if self.terminals.contains(monitor_id) {
            return self
                .terminals
                .stop_unscoped(monitor_id)
                .map(|summary| MonitorStopOutcome { summary });
        }
        let state = self
            .lookup(monitor_id)
            .ok_or_else(|| MonitorError::NotFound(monitor_id.into()))?;
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if inner.status == ProcessStatus::Running
            && let Some(sender) = inner.abort.take()
        {
            let _ = sender.send(());
        }
        while inner.status == ProcessStatus::Running {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(MonitorError::Invalid("stop requested but termination is not confirmed; inspect shell.read or shell.list before retrying".into()));
            }
            let (updated, _) = state
                .changed
                .wait_timeout(inner, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            inner = updated;
        }
        drop(inner);
        Ok(MonitorStopOutcome {
            summary: state.snapshot(),
        })
    }
}

impl Drop for MonitorRegistry {
    fn drop(&mut self) {
        let monitors = self
            .monitors
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for state in monitors.values() {
            let mut inner = state
                .inner
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(abort) = inner.abort.take()
                && abort.send(()).is_err()
            {
                tracing::debug!(
                    monitor_id = %state.monitor_id,
                    "monitor abort receiver had already completed during registry shutdown"
                );
            }
            // Let the runner receive the abort signal and terminate its whole
            // process tree. Aborting the task here would only drop the direct
            // child handle and could leave descendants alive with inherited
            // stdout/stderr pipes.
            inner.worker.take();
        }
    }
}

fn request_abort(state: &MonitorState) {
    let mut inner = state
        .inner
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(sender) = inner.abort.take() {
        let _ = sender.send(());
    }
    state.changed.notify_all();
}

fn collect_events_locked(
    state: &MonitorState,
    inner: &MonitorInner,
    since_seq: u64,
    limit: usize,
) -> MonitorRead {
    let status = inner.status;
    let exit_code = inner.exit_code;
    let mut events = Vec::with_capacity(limit.min(64));
    for event in inner
        .buffer
        .iter()
        .filter(|e| e.seq > since_seq)
        .take(limit)
    {
        events.push(event.clone());
    }
    let global_last = state.last_seq.load(Ordering::Acquire);
    let last_seq_in_batch = events
        .last()
        .map(|e| e.seq)
        .unwrap_or(global_last.max(since_seq));
    let has_more = global_last > last_seq_in_batch;
    MonitorRead {
        monitor_id: state.monitor_id.clone(),
        output_resource: state
            .launch
            .output
            .as_ref()
            .map(crate::tool::ToolOutputStreams::reference),
        status,
        ready: state.watch.lock().unwrap().ready,
        events,
        last_seq: last_seq_in_batch,
        next_event_offset: 0,
        has_more,
        dropped_lines: state.dropped_lines.load(Ordering::Acquire),
        exit_code,
        completion_reason: inner.completion_reason.clone(),
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_monitor(
    state: Arc<MonitorState>,
    argv: Option<Vec<String>>,
    command: String,
    workdir: std::path::PathBuf,
    env: HashMap<String, String>,
    capture_stderr: bool,
    persistent: bool,
    timeout_ms: u64,
    abort_rx: tokio::sync::oneshot::Receiver<()>,
) {
    let mut cmd = match argv {
        Some(argv) => {
            let Some((program, args)) = argv
                .split_first()
                .filter(|(program, _)| !program.is_empty())
            else {
                mark_failed(&state, "empty explicit process command".into());
                return;
            };
            let mut cmd = Command::new(program);
            cmd.args(args);
            cmd
        }
        None => build_command(&command),
    };
    cmd.current_dir(&workdir);
    cmd.env_clear();
    cmd.envs(crate::tool::shell::sanitize_env(&env));
    cmd.stdin(Stdio::null());
    cmd.stdout(Stdio::piped());
    if capture_stderr {
        cmd.stderr(Stdio::piped());
    } else {
        cmd.stderr(Stdio::null());
    }

    let mut child = match agena_process::spawn(cmd) {
        Ok(child) => child,
        Err(err) => {
            mark_failed(&state, format!("failed to spawn: {err}"));
            return;
        }
    };
    {
        let mut inner = state
            .inner
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        inner.spawned = true;
    }
    *state.last_activity.lock().unwrap() = Instant::now();
    state.changed.notify_all();
    let stdout = child.stdout().take();
    let stderr = if capture_stderr {
        child.stderr().take()
    } else {
        None
    };
    let stdout_task = stdout.map(|reader| {
        tokio::spawn(stream_lines(
            Arc::clone(&state),
            reader,
            ProcessStream::Stdout,
        ))
    });
    let stderr_task = stderr.map(|reader| {
        tokio::spawn(stream_lines(
            Arc::clone(&state),
            reader,
            ProcessStream::Stderr,
        ))
    });

    // The registry can abort this runner during shutdown. Scope its readers
    // as well, even if a descendant retains a pipe after the child is killed.
    struct ReaderGuard(Vec<tokio::task::AbortHandle>);
    impl Drop for ReaderGuard {
        fn drop(&mut self) {
            for reader in &self.0 {
                reader.abort();
            }
        }
    }
    let notification_task = tokio::spawn(watch::deliver_notifications(Arc::clone(&state)));
    let _readers = ReaderGuard(
        stdout_task
            .iter()
            .chain(stderr_task.iter())
            .map(tokio::task::JoinHandle::abort_handle)
            .chain(std::iter::once(notification_task.abort_handle()))
            .collect(),
    );

    let mut abort_rx = abort_rx;

    let timeout_sleep = if persistent {
        None
    } else {
        Some(tokio::time::sleep(Duration::from_millis(timeout_ms)))
    };
    tokio::pin!(timeout_sleep);
    let outcome = loop {
        let quiet_wait = watch::wait_for_quiet(&state);
        tokio::pin!(quiet_wait);
        let outcome = tokio::select! {
        biased;
        _ = &mut abort_rx => TerminationCause::Stopped,
        (condition, revision) = watch::wait_for_condition(&state) => TerminationCause::Condition(condition, revision),
        revision = &mut quiet_wait => TerminationCause::WatchQuiet(revision),
        _ = async {
            if let Some(sleep) = timeout_sleep.as_mut().as_pin_mut() {
                sleep.await
            } else {
                std::future::pending::<()>().await
            }
        } => TerminationCause::TimedOut,
        result = child.wait() => match result {
            Ok(status) => TerminationCause::Exited(status.code()),
            Err(error) => TerminationCause::WaitError(
                agena_failure::diagnostic::format_error_chain_with_context(
                    "failed to wait for the monitored process",
                    &error,
                ),
            ),
        },
        };
        // Commit termination under the same state/configuration lock order
        // used by watch replacement. A removed/changed policy cannot kill the
        // process through an already-ready old quiet/condition future.
        let mut inner = state.inner.lock().unwrap();
        let watch = state.watch.lock().unwrap();
        match &outcome {
            TerminationCause::Condition(_, revision)
                if *revision != watch.revision || watch.outcome == 0 =>
            {
                continue;
            }
            TerminationCause::WatchQuiet(revision) => {
                let quiet = watch
                    .policy
                    .as_ref()
                    .and_then(|policy| policy.quiet_period_ms);
                let last = (*state.last_activity.lock().unwrap()).max(watch.configured_at);
                if *revision != watch.revision
                    || quiet.is_none_or(|ms| last.elapsed() < Duration::from_millis(ms))
                {
                    continue;
                }
            }
            _ => {}
        }
        inner.ending = true;
        break outcome;
    };

    let (mut final_status, final_exit_code, mut completion_reason) = match outcome {
        TerminationCause::Stopped => {
            terminate_monitored_child(&state, &mut child, ProcessStatus::Stopped, "explicit_stop")
                .await
        }
        TerminationCause::TimedOut => {
            terminate_monitored_child(&state, &mut child, ProcessStatus::TimedOut, "timeout").await
        }
        TerminationCause::Condition(PatternOutcome::Success, _) => {
            terminate_monitored_child(&state, &mut child, ProcessStatus::Exited, "success_pattern")
                .await
        }
        TerminationCause::Condition(PatternOutcome::Failure, _) => {
            terminate_monitored_child(&state, &mut child, ProcessStatus::Failed, "failure_pattern")
                .await
        }
        TerminationCause::WatchQuiet(_) => {
            terminate_monitored_child(&state, &mut child, ProcessStatus::Exited, "quiet_period")
                .await
        }
        TerminationCause::Exited(code) => (
            if code == Some(0) {
                ProcessStatus::Exited
            } else {
                ProcessStatus::Failed
            },
            code,
            "process_exit".to_string(),
        ),
        TerminationCause::WaitError(reason) => {
            push_event(
                &state,
                ProcessStream::Stderr,
                format!("wait failed: {reason}"),
            );
            terminate_monitored_child(&state, &mut child, ProcessStatus::Failed, "wait_error").await
        }
    };

    // A shell may exit while a descendant still owns inherited pipes.
    // `process-wrap` targets the complete process group or Job Object.
    if let Err(error) = child.start_kill() {
        push_event(
            &state,
            ProcessStream::Stderr,
            agena_failure::diagnostic::format_error_chain_with_context(
                "failed to terminate the remaining monitored process tree",
                &error,
            ),
        );
        final_status = ProcessStatus::Failed;
        completion_reason = "process_tree_cleanup_failed".to_string();
    }
    join_stream_tasks(&state, stdout_task, stderr_task).await;
    notification_task.abort();
    watch::flush_pending(&state);
    // Fast commands may exit before their final output is framed. Reconcile
    // observed conditions after draining, without masking stop/timeout/cleanup
    // failures or a nonzero natural exit with a late success pattern.
    if matches!(
        completion_reason.as_str(),
        "process_exit" | "success_pattern" | "quiet_period"
    ) {
        match state.watch.lock().unwrap().outcome {
            2 => {
                final_status = ProcessStatus::Failed;
                completion_reason = "failure_pattern".to_owned();
            }
            1 if final_status == ProcessStatus::Exited => {
                completion_reason = "success_pattern".to_owned();
            }
            _ => {}
        }
    }
    let suppress_notification = {
        let mut inner = state.inner.lock().unwrap();
        inner.status = final_status;
        inner.exit_code = final_exit_code;
        inner.completion_reason = Some(completion_reason);
        inner.ended_at_ms = Some(Utc::now().timestamp_millis());
        inner.abort = None;
        inner.worker = None;
        if inner.active_waiters > 0 {
            inner.completion_suppressed = true;
            true
        } else {
            false
        }
    };
    state.finished_tx.send_replace(true);
    if let Some(output) = &state.launch.output {
        output.finish_activity(&state.snapshot()).await;
    }
    state.changed.notify_all();
    if let Some(listener) = state.listener.as_ref() {
        listener.on_finished_with_notification(&state.snapshot(), !suppress_notification);
    }
}

async fn terminate_monitored_child(
    state: &MonitorState,
    child: &mut ManagedChild,
    success_status: ProcessStatus,
    completion_reason: &str,
) -> (ProcessStatus, Option<i32>, String) {
    match child.terminate(Duration::from_millis(150)).await {
        Ok(status) => (success_status, status.code(), completion_reason.to_string()),
        Err(error) => {
            push_event(
                state,
                ProcessStream::Stderr,
                agena_failure::diagnostic::format_error_chain_with_context(
                    format!("failed to terminate monitored process ({completion_reason})"),
                    &error,
                ),
            );
            (
                ProcessStatus::Failed,
                None,
                format!("{completion_reason}_termination_failed"),
            )
        }
    }
}

async fn join_stream_tasks(
    state: &MonitorState,
    stdout: Option<tokio::task::JoinHandle<()>>,
    stderr: Option<tokio::task::JoinHandle<()>>,
) {
    let (timed_out, [stdout, stderr]) =
        crate::process_output::drain_streams([stdout, stderr], Duration::from_secs(2)).await;
    if timed_out {
        if let Some(output) = &state.launch.output {
            output.record_loss(
                agena_domain::ContentKind::Log,
                0,
                "background output pipes did not close before capture deadline",
            );
        }
        tracing::warn!(
            target: "agena_runtime::monitor",
            "background process output readers exceeded the 2 second capture deadline"
        );
    }
    for (stream, result) in [("stdout", stdout), ("stderr", stderr)] {
        if let Some(Err(error)) = result
            && !(timed_out && error.is_cancelled())
        {
            if let Some(output) = &state.launch.output {
                output.record_loss(
                    agena_domain::ContentKind::Log,
                    0,
                    &format!("background {stream} reader task failed: {error}"),
                );
            }
            tracing::error!(
                target: "agena_runtime::monitor",
                stream,
                %error,
                "background process reader task failed"
            );
        }
    }
}

enum TerminationCause {
    Stopped,
    TimedOut,
    Condition(PatternOutcome, u64),
    WatchQuiet(u64),
    Exited(Option<i32>),
    WaitError(String),
}

#[derive(Debug, Clone, Copy)]
enum PatternOutcome {
    Success,
    Failure,
}

async fn supervise_runner(
    state: Arc<MonitorState>,
    runner: impl std::future::Future<Output = ()> + Send,
) {
    if std::panic::AssertUnwindSafe(runner)
        .catch_unwind()
        .await
        .is_err()
        && state.snapshot().status == ProcessStatus::Running
    {
        mark_failed(
            &state,
            "background worker panicked; external process ownership was interrupted".into(),
        );
    }
}

fn mark_failed(state: &MonitorState, reason: String) {
    push_event(state, ProcessStream::Stderr, reason);
    let suppress_notification = {
        let mut inner = state.inner.lock().unwrap();
        inner.status = ProcessStatus::Failed;
        inner.completion_reason = Some("runtime_failure".to_string());
        inner.ended_at_ms = Some(Utc::now().timestamp_millis());
        inner.abort = None;
        inner.worker = None;
        if inner.active_waiters > 0 {
            inner.completion_suppressed = true;
            true
        } else {
            false
        }
    };
    state.finished_tx.send_replace(true);
    if let Some(output) = state.launch.output.clone() {
        let summary = state.snapshot();
        tokio::spawn(async move {
            output.finish_activity(&summary).await;
        });
    }
    state.changed.notify_all();
    if let Some(listener) = state.listener.as_ref() {
        listener.on_finished_with_notification(&state.snapshot(), !suppress_notification);
    }
}

// Observe pipe activity before archival backpressure or newline framing.
// Progress without a newline, filtered lines and overlong records must also
// reset a watched command's quiet-period deadline.
struct ProcessActivityReader<R> {
    reader: R,
    state: Arc<MonitorState>,
}

impl<R: tokio::io::AsyncRead + Unpin> tokio::io::AsyncRead for ProcessActivityReader<R> {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
        buffer: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let this = self.get_mut();
        let before = buffer.filled().len();
        let result = std::pin::Pin::new(&mut this.reader).poll_read(cx, buffer);
        if buffer.filled().len() > before {
            *this.state.last_activity.lock().unwrap() = Instant::now();
        }
        result
    }
}

async fn stream_lines<R>(state: Arc<MonitorState>, reader: R, stream: ProcessStream)
where
    R: tokio::io::AsyncRead + Unpin + Send,
{
    use tokio::io::AsyncReadExt;
    let mut reader = ProcessActivityReader {
        reader,
        state: Arc::clone(&state),
    };
    let mut bytes = [0_u8; 8 * 1024];
    let mut utf8 = Utf8StreamDecoder::new();
    let mut matcher = OutputMatcher::default();
    loop {
        tokio::task::consume_budget().await;
        match reader.read(&mut bytes).await {
            Ok(count) => {
                if count != 0 {
                    *state.last_activity.lock().unwrap() = Instant::now();
                }
                let text = if count == 0 {
                    utf8.finish()
                } else {
                    utf8.push(&bytes[..count])
                };
                if !text.is_empty() {
                    if let Some(writer) = &state.launch.output {
                        let channel = match stream {
                            ProcessStream::Stdout => agena_domain::CommandOutputStream::Stdout,
                            ProcessStream::Stderr => agena_domain::CommandOutputStream::Stderr,
                        };
                        let byte_count = text.len();
                        if let Err(error) = writer.try_log(channel, &text) {
                            writer.record_loss(
                                agena_domain::ContentKind::Log,
                                byte_count,
                                &error.to_string(),
                            );
                        }
                    }
                    let event = push_output_event(&state, stream, text, true);
                    matcher.push(&state, &event);
                }
                if count == 0 {
                    matcher.finish(&state);
                    break;
                }
            }
            Err(error) => {
                if let Some(output) = &state.launch.output {
                    output.record_loss(
                        agena_domain::ContentKind::Log,
                        0,
                        &format!("background output pipe read failed: {error}"),
                    );
                }
                push_event(
                    &state,
                    ProcessStream::Stderr,
                    format!("background output pipe read failed: {error}"),
                );
                break;
            }
        }
    }
}

fn push_event(state: &MonitorState, stream: ProcessStream, line: String) {
    push_output_event(state, stream, line, false);
}

fn push_output_event(
    state: &MonitorState,
    stream: ProcessStream,
    line: String,
    chunk: bool,
) -> ProcessEvent {
    let mut inner = state.inner.lock().unwrap();
    // Assign and append under one lock: concurrent stdout/stderr must not
    // insert an older sequence after a newer cursor has already been read.
    let seq = state.last_seq.fetch_add(1, Ordering::AcqRel) + 1;
    let event = ProcessEvent {
        seq,
        stream,
        ts_ms: Utc::now().timestamp_millis(),
        line,
        chunk,
        notification: None,
        notification_seq: None,
    };
    inner.buffered_bytes += event.line.len();
    inner.buffer.push_back(event.clone());
    while inner.buffer.len() > state.capacity || inner.buffered_bytes > MAX_BUFFER_BYTES {
        if let Some(evicted) = inner.buffer.pop_front() {
            inner.buffered_bytes -= evicted.line.len();
            state.dropped_lines.fetch_add(1, Ordering::AcqRel);
        }
    }
    drop(inner);
    state.changed.notify_all();
    event
}

fn build_command(command: &str) -> Command {
    if cfg!(windows) {
        let mut cmd = Command::new("cmd.exe");
        cmd.args(["/d", "/s", "/c", command]);
        cmd
    } else {
        let mut cmd = Command::new("/bin/sh");
        cmd.args(["-lc", command]);
        cmd
    }
}

#[cfg(all(test, unix))]
mod waiter_replay_tests {
    use super::*;
    use crate::{MonitorStartParams, TerminalOwner};
    use std::sync::atomic::AtomicUsize;

    #[derive(Debug, Default)]
    struct RecordingListener {
        notify_count: AtomicUsize,
    }

    impl MonitorListener for RecordingListener {
        fn on_finished(&self, summary: &ProcessSummary) {
            self.on_finished_with_notification(summary, true);
        }

        fn on_finished_with_notification(&self, _summary: &ProcessSummary, notify: bool) {
            if notify {
                self.notify_count.fetch_add(1, Ordering::SeqCst);
            }
        }
    }

    #[tokio::test]
    async fn watch_ignores_overflowed_records_until_the_next_line() {
        let directory = tempfile::tempdir().unwrap();
        let registry = MonitorRegistry::from_handle(tokio::runtime::Handle::current());
        for (tail, expected) in [
            ("SUCCESS", "process_exit"),
            ("SUCCESS\\n", "process_exit"),
            ("continuation\\nSUCCESS", "success_pattern"),
        ] {
            let command = format!("printf '%070000d{tail}' 0");
            let params = MonitorStartParams {
                output: None,
                argv: Some(vec!["/bin/sh".into(), "-c".into(), command.clone()]),
                owner: None,
                process_id: None,
                command,
                description: "watch line framing".into(),
                workdir: directory.path().to_owned(),
                timeout_ms: Some(5000),
                persistent: false,
                monitored: true,
                watch: Some(ShellWatchPolicy {
                    success_pattern: Some("SUCCESS$".into()),
                    pattern_kind: ShellMonitorPatternKind::Regex,
                    ..Default::default()
                }),
                include_pattern: None,
                success_pattern: None,
                failure_pattern: None,
                quiet_period_ms: None,
                max_buffered_lines: None,
                capture_stderr: true,
                env: HashMap::new(),
            };
            let id = registry.start(params).unwrap().summary.process_id;
            let mut handle = registry.wait_handle(&id).unwrap();
            tokio::time::timeout(Duration::from_secs(5), handle.wait_exited())
                .await
                .unwrap();
            let result = handle.collect_snapshot(ShellWakeReason::Timeout, None, 0);
            assert_eq!(result.read.completion_reason.as_deref(), Some(expected));
            assert_eq!(result.watch_split_records, 1);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_waiter_replays_suppressed_completion_notification() {
        let dir = tempfile::tempdir().unwrap();
        let listener = Arc::new(RecordingListener::default());
        let registry = MonitorRegistry::from_handle(tokio::runtime::Handle::current())
            .with_monitor_listener(listener.clone());
        let params = MonitorStartParams {
            output: None,
            argv: Some(vec![
                "/bin/sh".into(),
                "-c".into(),
                "sleep 0.1; echo hello_after_cancel".into(),
            ]),
            owner: Some(TerminalOwner {
                workspace: dir.path().to_path_buf(),
                session_id: Some(1),
            }),
            process_id: None,
            command: "sleep 0.1; echo hello_after_cancel".to_owned(),
            description: "cancelled waiter replay".to_owned(),
            workdir: dir.path().to_path_buf(),
            timeout_ms: Some(20_000),
            persistent: false,
            monitored: false,
            watch: None,
            include_pattern: None,
            success_pattern: None,
            failure_pattern: None,
            quiet_period_ms: None,
            max_buffered_lines: None,
            capture_stderr: true,
            env: HashMap::from([("PATH".into(), "/usr/bin:/bin".into())]),
        };
        let pid = registry.start(params.clone()).unwrap().summary.process_id;

        let mut handle = registry.wait_handle(&pid).unwrap();
        tokio::time::timeout(Duration::from_secs(5), handle.wait_exited())
            .await
            .expect("process should exit");
        assert_eq!(listener.notify_count.load(Ordering::SeqCst), 0);

        drop(handle);
        assert_eq!(listener.notify_count.load(Ordering::SeqCst), 1);

        let tail = registry.recent_output_tail(&pid, 2048).unwrap_or_default();
        assert!(
            tail.contains("hello_after_cancel"),
            "expected recent_output_tail to contain output, got: {tail}"
        );

        let mut params = params;
        params.command = "printf '%070000d' 0".into();
        params.argv = Some(vec!["/bin/sh".into(), "-c".into(), params.command.clone()]);
        params.watch = Some(ShellWatchPolicy {
            failure_pattern: Some("watch record split".into()),
            ..Default::default()
        });
        let late_pid = registry.start(params).unwrap().summary.process_id;
        tokio::time::timeout(Duration::from_secs(5), async {
            while listener.notify_count.load(Ordering::SeqCst) < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("second process should finish without a completion subscriber");
        let mut late = registry.wait_handle(&late_pid).unwrap();
        tokio::time::timeout(Duration::from_millis(100), late.wait_exited())
            .await
            .expect("a late subscriber should see completion immediately");
        let result = late.collect_snapshot(ShellWakeReason::Timeout, None, 0);
        assert_eq!(result.wake_reason, ShellWakeReason::Exited);
        assert_eq!(
            result.read.completion_reason.as_deref(),
            Some("process_exit")
        );
        assert!(result.watch_split_records > 0);
    }
}
