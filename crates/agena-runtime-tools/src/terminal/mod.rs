//! Persistent PTY sessions, owned by the same runtime as ordinary shell jobs.
//!
//! One bounded driver per live terminal owns its OS handles. Tool calls share
//! an interaction lock, while stop/shutdown bypass that lock. Neither output
//! backpressure nor a blocked input writer may prevent process cleanup.

pub(crate) mod call;
mod driver;

mod osc_guard;
mod protocol;
mod screen;
mod state;

use crate::{MonitorError, MonitorListener};
use agena_domain::{ProcessEvent, ProcessStatus, ProcessSummary, TerminalScreen};
use agena_runtime_contracts::part::ShellSignal;
use state::{Control, Request, State};
use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, Mutex, MutexGuard, mpsc},
    time::{Duration, Instant},
};
use tokio_util::sync::CancellationToken;

const MAX_ACTIVE: usize = 16;
const MAX_HISTORY: usize = 64;
pub(crate) const MAX_INPUT_BYTES: usize = 64 * 1024;
const MAX_BUFFER_BYTES: usize = 1024 * 1024;
const MAX_BUFFER_EVENTS: usize = 2048;

const MAX_WAIT_MS: u64 = 30_000;

/// Trusted owner; never deserialized from model tool arguments. Stateless MCP
/// calls share the runtime's workspace owner, not an Agena conversation owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TerminalOwner {
    pub workspace: PathBuf,
    pub session_id: Option<i64>,
    pub acp_scope: bool,
}

#[derive(Debug, Clone)]
/// Parameters for opening a new PTY-backed interactive terminal session.
pub struct TerminalStartParams {
    pub output: Option<crate::tool::ToolOutputStreams>,
    pub process_id: Option<String>,
    pub owner: TerminalOwner,
    pub command: Vec<String>,
    pub display_command: String,
    pub description: String,
    pub workdir: PathBuf,
    pub env: HashMap<String, String>,
    pub rows: u16,
    pub cols: u16,
    pub timeout_ms: Option<u64>,
}

#[derive(Debug, Clone)]
/// Snapshot and incremental event slice returned by reading an interactive terminal.
pub struct TerminalRead {
    pub summary: ProcessSummary,
    pub events: Vec<ProcessEvent>,
    pub output: String,
    pub last_seq: u64,
    pub next_event_offset: u32,
    pub has_more: bool,
    pub dropped_bytes: u64,
    pub output_gap_since_seq: Option<u64>,
    pub screen: TerminalScreen,
}

#[derive(Debug, Clone)]
/// Terminal read paired with the `ShellWakeReason` that concluded a wait operation.
pub struct TerminalWaitSnapshot {
    pub read: TerminalRead,
    pub wake_reason: crate::ShellWakeReason,
    pub waited_ms: u64,
    pub elapsed_ms: u64,
    pub idle_ms: u64,
    pub omitted_events: usize,
    pub total_unread_events: usize,
    pub recovery_since_seq: Option<u64>,
    pub recovery_event_offset: u32,
}

/// Asynchronous handle for awaiting terminal exit and collecting a final wait snapshot.
pub struct TerminalWaitHandle {
    state: Arc<State>,
    finished_rx: tokio::sync::watch::Receiver<bool>,
}

impl std::fmt::Debug for TerminalWaitHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalWaitHandle")
            .field("process_id", &self.state.id)
            .finish()
    }
}

impl TerminalWaitHandle {
    /// Waits until the underlying terminal process has exited.
    pub async fn wait_exited(&mut self) {
        let _ = self.finished_rx.wait_for(|done| *done).await;
    }

    /// Collects a terminal snapshot annotated with `requested_wake` (or `Exited` if already done).
    pub fn collect_snapshot(
        &self,
        requested_wake: crate::ShellWakeReason,
        max_output_bytes: Option<u32>,
        include_screen: bool,
        waited_ms: u64,
    ) -> TerminalWaitSnapshot {
        self.state.collect_wait_snapshot(
            requested_wake,
            max_output_bytes,
            include_screen,
            waited_ms,
        )
    }
}

/// Project bounded, read-only terminal bytes without enabling terminal side effects.
pub fn display_terminal_contents(bytes: &[u8], rows: u16, cols: u16) -> String {
    let mut parser = vt100::Parser::new(rows.clamp(1, 96), cols.clamp(1, 240), 0);
    let filtered = osc_guard::OscGuard::default().filter(bytes);
    parser.process(&filtered);
    parser.screen().contents()
}

/// Thread-safe registry of live PTY-backed interactive terminal sessions.
pub struct TerminalRegistry {
    sessions: Mutex<HashMap<String, Arc<State>>>,
    listener: Option<Arc<dyn MonitorListener>>,
    runtime: Option<tokio::runtime::Handle>,
    closed: std::sync::atomic::AtomicBool,
}

impl Default for TerminalRegistry {
    fn default() -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            listener: None,
            runtime: tokio::runtime::Handle::try_current().ok(),
            closed: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

impl std::fmt::Debug for TerminalRegistry {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TerminalRegistry")
            .field("sessions", &lock(&self.sessions).len())
            .finish()
    }
}

impl TerminalRegistry {
    pub(crate) fn from_handle(handle: tokio::runtime::Handle) -> Self {
        Self {
            sessions: Mutex::new(HashMap::new()),
            listener: None,
            runtime: Some(handle),
            closed: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Close admission and request termination even when an executor retains
    /// this registry after runtime shutdown. It does not block the async caller.
    pub fn shutdown(&self) {
        let sessions = lock(&self.sessions);
        self.closed
            .store(true, std::sync::atomic::Ordering::Release);
        for state in sessions.values() {
            state.request_stop(true);
        }
    }

    /// End the PTYs of one actual Agena session, not of an individual turn.
    pub fn stop_session(&self, session_id: i64) {
        for state in lock(&self.sessions).values() {
            if state.owner.session_id == Some(session_id) {
                state.request_stop(true);
            }
        }
    }

    pub(crate) fn set_listener(&mut self, listener: Arc<dyn MonitorListener>) {
        self.listener = Some(listener);
    }

    /// Spawns a new interactive PTY terminal session and registers it under `params.owner`.
    pub fn start(
        &self,
        params: TerminalStartParams,
        wait_ms: u64,
    ) -> Result<TerminalRead, MonitorError> {
        self.start_cancellable(params, wait_ms, CancellationToken::new())
    }

    pub(crate) fn start_cancellable(
        &self,
        params: TerminalStartParams,
        wait_ms: u64,
        cancel: CancellationToken,
    ) -> Result<TerminalRead, MonitorError> {
        self.start_cancellable_with_output(params, wait_ms, None, true, cancel, None)
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_cancellable_with_output(
        &self,
        params: TerminalStartParams,
        wait_ms: u64,
        max_output_bytes: Option<u32>,
        include_screen: bool,
        cancel: CancellationToken,
        execution_policy: Option<String>,
    ) -> Result<TerminalRead, MonitorError> {
        call::check(&cancel)?;
        validate_size(params.rows, params.cols)?;
        validate_wait(wait_ms)?;
        if params.command.is_empty() || !params.workdir.is_dir() {
            return Err(invalid(
                "terminal requires a command and an existing working directory",
            ));
        }
        if params
            .timeout_ms
            .is_some_and(|ms| ms == 0 || ms > 86_400_000)
        {
            return Err(invalid(
                "terminal timeout_ms must be 1–86400000 ms or omitted",
            ));
        }
        let id = params
            .process_id
            .clone()
            .unwrap_or_else(|| format!("pty_{}", uuid::Uuid::new_v4().simple()));
        if id.is_empty() {
            return Err(invalid("terminal process id must not be empty"));
        }
        let (tx, rx) = mpsc::sync_channel(8);
        let state;
        {
            let mut sessions = lock(&self.sessions);
            if self.closed.load(std::sync::atomic::Ordering::Acquire) {
                return Err(invalid("terminal registry is shut down"));
            }
            if let Some(existing) = sessions.get(&id) {
                if existing.owner != params.owner
                    || existing.command != params.display_command
                    || existing.execution_policy != execution_policy
                    || existing.workdir != params.workdir
                    || !existing.output_matches(&params.output)
                {
                    return Err(invalid(
                        "terminal launch identity belongs to another operation",
                    ));
                }
                let existing = Arc::clone(existing);
                drop(sessions);
                // Replaying a launch returns the same output/identity and never spawns again.
                // A concurrent replay still waits for actual process creation;
                // cancelling it must not stop the original caller's terminal.
                existing.confirm_started(&cancel, false)?;
                return existing.read_options_cancellable(
                    crate::ProcessReadOptions {
                        since_seq: Some(0),
                        wait_ms,
                        max_output_bytes,
                        ..Default::default()
                    },
                    include_screen,
                    &cancel,
                );
            }
            if sessions.values().filter(|s| s.is_running()).count() >= MAX_ACTIVE {
                return Err(invalid(
                    "too many live terminals (maximum 16); stop an unused terminal first",
                ));
            }
            while sessions.len() >= MAX_HISTORY {
                let oldest = sessions
                    .iter()
                    .filter(|(_, s)| !s.is_running())
                    .min_by_key(|(_, s)| s.started_at_ms)
                    .map(|(id, _)| id.clone());
                if let Some(oldest) = oldest {
                    sessions.remove(&oldest);
                } else {
                    break;
                }
            }
            if let Some(output) = &params.output {
                if self.runtime.is_none() {
                    return Err(MonitorError::RuntimeMissing);
                }
                output
                    .register_external_launch()
                    .map_err(|error| invalid(error.to_string()))?;
            }
            state = Arc::new(State::new(
                id.clone(),
                &params,
                tx,
                self.listener.clone(),
                execution_policy,
            ));
            if let Some(runtime) = &self.runtime {
                state.start_archive(runtime);
            }
            sessions.insert(id, Arc::clone(&state));
        }
        let worker_state = Arc::clone(&state);
        let launch_cancel = cancel.clone();
        let runtime = self.runtime.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("agena-pty".into())
            .spawn(move || {
                // Runtime activity/completion observers spawn Tokio tasks.
                // Native PTY threads must enter their owning runtime first.
                let _entered = runtime.as_ref().map(tokio::runtime::Handle::enter);
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    driver::run(&worker_state, params, rx, launch_cancel);
                }));
                if result.is_err() {
                    worker_state.finish(ProcessStatus::Failed, None, "terminal_driver_panicked");
                }
            })
        {
            state.append(format!("Terminal driver could not start: {error}\r\n").as_bytes());
            state.finish(ProcessStatus::Failed, None, "driver_start_failed");
        }
        state.confirm_started(&cancel, true)?;
        state.read_options_cancellable(
            crate::ProcessReadOptions {
                wait_ms,
                max_output_bytes,
                ..Default::default()
            },
            include_screen,
            &cancel,
        )
    }

    /// Returns `true` if a terminal with `id` exists in this registry.
    pub fn contains(&self, id: &str) -> bool {
        lock(&self.sessions).contains_key(id)
    }

    /// Returns `true` if terminal `id` exists and belongs to `owner`.
    pub fn is_owned(&self, id: &str, owner: &TerminalOwner) -> bool {
        lock(&self.sessions)
            .get(id)
            .is_some_and(|s| &s.owner == owner)
    }

    /// Verifies that `owner` is authorized to access terminal `id`.
    pub fn authorize(&self, id: &str, owner: &TerminalOwner) -> Result<(), MonitorError> {
        self.lookup(id, Some(owner)).map(|_| ())
    }

    /// Returns `ProcessSummary` records for all terminals tracked by this registry.
    pub fn list(&self) -> Vec<ProcessSummary> {
        lock(&self.sessions).values().map(|s| s.summary()).collect()
    }

    pub(crate) fn list_session(&self, session_id: i64) -> Vec<ProcessSummary> {
        lock(&self.sessions)
            .values()
            .filter(|state| state.owner.session_id == Some(session_id))
            .map(|state| state.summary())
            .collect()
    }

    pub(crate) fn summary(&self, id: &str) -> Option<ProcessSummary> {
        self.lookup(id, None).ok().map(|session| session.summary())
    }

    /// Reads the current virtual screen snapshot and retained events for terminal `id`.
    pub fn read(
        &self,
        id: &str,
        owner: &TerminalOwner,
        since_seq: Option<u64>,
        wait_ms: u64,
        limit: Option<u32>,
    ) -> Result<TerminalRead, MonitorError> {
        self.lookup(id, Some(owner))?
            .read(since_seq, wait_ms, limit)
    }

    pub(crate) fn read_with_output(
        &self,
        id: &str,
        owner: &TerminalOwner,
        options: crate::ProcessReadOptions,
        include_screen: bool,
        cancel: &CancellationToken,
    ) -> Result<TerminalRead, MonitorError> {
        self.lookup(id, Some(owner))?
            .read_options_cancellable(options, include_screen, cancel)
    }

    pub(crate) fn read_unscoped(
        &self,
        id: &str,
        since_seq: u64,
        wait_ms: u64,
        limit: Option<u32>,
    ) -> Result<TerminalRead, MonitorError> {
        self.lookup(id, None)?.read(Some(since_seq), wait_ms, limit)
    }

    /// Writes raw input bytes to terminal `id` and optionally reads the updated screen state.
    pub fn write(
        &self,
        id: &str,
        owner: &TerminalOwner,
        chars: &str,
        since_seq: Option<u64>,
        wait_ms: u64,
    ) -> Result<TerminalRead, MonitorError> {
        self.write_cancellable(
            id,
            owner,
            chars,
            since_seq,
            wait_ms,
            &CancellationToken::new(),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn write_cancellable(
        &self,
        id: &str,
        owner: &TerminalOwner,
        chars: &str,
        since_seq: Option<u64>,
        wait_ms: u64,
        cancel: &CancellationToken,
    ) -> Result<TerminalRead, MonitorError> {
        self.write_selected_output(
            id,
            owner,
            chars,
            crate::ProcessReadOptions {
                since_seq,
                wait_ms,
                ..Default::default()
            },
            true,
            cancel,
            crate::process_output::OutputSelection::WholeEvents,
            None,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn write_with_output(
        &self,
        id: &str,
        owner: &TerminalOwner,
        chars: &str,
        options: crate::ProcessReadOptions,
        include_screen: bool,
        cancel: &CancellationToken,
        execution_policy: &str,
    ) -> Result<TerminalRead, MonitorError> {
        self.write_selected_output(
            id,
            owner,
            chars,
            options,
            include_screen,
            cancel,
            crate::process_output::OutputSelection::Resumable,
            Some(execution_policy),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn write_selected_output(
        &self,
        id: &str,
        owner: &TerminalOwner,
        chars: &str,
        options: crate::ProcessReadOptions,
        include_screen: bool,
        cancel: &CancellationToken,
        selection: crate::process_output::OutputSelection,
        execution_policy: Option<&str>,
    ) -> Result<TerminalRead, MonitorError> {
        call::check(cancel)?;
        let wait_ms = options.wait_ms;
        validate_wait(wait_ms)?;
        if chars.len() > MAX_INPUT_BYTES {
            return Err(invalid(
                "terminal input exceeds 65536 bytes; split it into smaller writes",
            ));
        }
        let state = self.lookup(id, Some(owner))?;
        let _interaction = call::interaction(&state.interaction, cancel)?;
        if state.execution_policy.as_deref() != execution_policy {
            return Err(invalid(
                "terminal execution settings or permissions changed; stop this terminal and open a new one before sending input",
            ));
        }
        state.validate_options_cursor(&options)?;
        if chars.is_empty() {
            return state.read_selected_locked(options, include_screen, cancel, selection);
        }
        state.control_cancellable(Control::Write(chars.as_bytes().to_vec()), cancel)?;
        state.read_after_write(options, include_screen, cancel, selection)
    }

    /// Returns a `TerminalWaitHandle` for awaiting exit or wake snapshots on terminal `id`.
    pub fn wait_handle(
        &self,
        id: &str,
        owner: &TerminalOwner,
    ) -> Result<TerminalWaitHandle, MonitorError> {
        let state = self.lookup(id, Some(owner))?;
        let finished_rx = state.subscribe_finished();
        Ok(TerminalWaitHandle { state, finished_rx })
    }

    /// Resizes the PTY and virtual terminal screen for terminal `id`.
    pub fn resize(
        &self,
        id: &str,
        owner: &TerminalOwner,
        rows: u16,
        cols: u16,
    ) -> Result<TerminalRead, MonitorError> {
        self.resize_cancellable(id, owner, rows, cols, &CancellationToken::new())
    }

    pub(crate) fn resize_cancellable(
        &self,
        id: &str,
        owner: &TerminalOwner,
        rows: u16,
        cols: u16,
        cancel: &CancellationToken,
    ) -> Result<TerminalRead, MonitorError> {
        call::check(cancel)?;
        validate_size(rows, cols)?;
        let state = self.lookup(id, Some(owner))?;
        let _interaction = call::interaction(&state.interaction, cancel)?;
        state.control_cancellable(Control::Resize(rows, cols), cancel)?;
        state.read_options_locked(
            crate::ProcessReadOptions {
                wait_ms: 100,
                ..Default::default()
            },
            true,
            cancel,
        )
    }

    /// Sends a signal or stop request to the child process of terminal `id`.
    pub fn signal(
        &self,
        id: &str,
        owner: &TerminalOwner,
        signal: ShellSignal,
    ) -> Result<TerminalRead, MonitorError> {
        self.signal_cancellable(id, owner, signal, &CancellationToken::new())
    }

    pub(crate) fn signal_cancellable(
        &self,
        id: &str,
        owner: &TerminalOwner,
        signal: ShellSignal,
        cancel: &CancellationToken,
    ) -> Result<TerminalRead, MonitorError> {
        call::check(cancel)?;
        let state = self.lookup(id, Some(owner))?;
        match signal {
            ShellSignal::Interrupt => {
                let since = state.summary().last_seq;
                state.control_cancellable(Control::Interrupt, cancel)?;
                // An out-of-band signal cannot wait behind a long output read.
                // Explicit cursors leave the automatic read cursor untouched.
                state.read_options_locked(
                    crate::ProcessReadOptions {
                        since_seq: Some(since),
                        wait_ms: 250,
                        ..Default::default()
                    },
                    false,
                    cancel,
                )
            }
            ShellSignal::Terminate | ShellSignal::Kill => {
                state.stop(matches!(signal, ShellSignal::Kill))?;
                state.read_options_cancellable(crate::ProcessReadOptions::default(), false, cancel)
            }
        }
    }

    pub(crate) fn stop_unscoped(&self, id: &str) -> Result<ProcessSummary, MonitorError> {
        let state = self.lookup(id, None)?;
        state.stop(false)?;
        Ok(state.summary())
    }

    fn lookup(&self, id: &str, owner: Option<&TerminalOwner>) -> Result<Arc<State>, MonitorError> {
        lock(&self.sessions)
            .get(id)
            .filter(|s| owner.is_none_or(|owner| &s.owner == owner))
            .cloned()
            .ok_or_else(|| MonitorError::NotFound(id.to_owned()))
    }
}

impl Drop for TerminalRegistry {
    fn drop(&mut self) {
        self.shutdown();
    }
}

pub(crate) fn validate_size(rows: u16, cols: u16) -> Result<(), MonitorError> {
    if rows == 0
        || cols == 0
        || rows > 200
        || cols > 400
        || u32::from(rows) * u32::from(cols) > 40_000
    {
        return Err(invalid(
            "terminal dimensions must be 1–200 rows, 1–400 columns, and at most 40000 cells",
        ));
    }
    Ok(())
}
fn validate_wait(wait_ms: u64) -> Result<(), MonitorError> {
    if wait_ms > MAX_WAIT_MS {
        Err(invalid("terminal wait must be between 0 and 30000 ms"))
    } else {
        Ok(())
    }
}
fn invalid(message: impl Into<String>) -> MonitorError {
    MonitorError::Invalid(message.into())
}
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod execution_policy_tests {
    use super::*;

    #[test]
    fn evicted_output_cursor_does_not_discard_the_write_acknowledgement() {
        let registry = TerminalRegistry::default();
        let workspace = tempfile::tempdir().unwrap();
        let owner = TerminalOwner {
            workspace: workspace.path().to_owned(),
            session_id: Some(1),
            acp_scope: false,
        };
        let params = TerminalStartParams {
            output: None,
            process_id: None,
            owner: owner.clone(),
            command: vec!["fixture".into()],
            display_command: "fixture".into(),
            description: String::new(),
            workdir: owner.workspace.clone(),
            env: HashMap::new(),
            rows: 24,
            cols: 80,
            timeout_ms: None,
        };
        let (sender, receiver) = mpsc::sync_channel(1);
        let state = Arc::new(State::new(
            "terminal".into(),
            &params,
            sender,
            None,
            Some("policy".into()),
        ));
        lock(&registry.sessions).insert(state.id.clone(), Arc::clone(&state));
        state.append(b"first");
        let writer = std::thread::spawn(move || {
            let request = receiver.recv_timeout(Duration::from_secs(2)).unwrap();
            assert!(matches!(request.control, Control::Write(ref chars) if chars == b"input"));
            // Evict the partial event after validation but before acknowledging the write.
            for _ in 0..MAX_BUFFER_EVENTS {
                state.append(b"next");
            }
            request.reply.send(Ok(())).unwrap();
        });
        let result = registry
            .write_with_output(
                "terminal",
                &owner,
                "input",
                crate::ProcessReadOptions {
                    since_seq: Some(0),
                    event_offset: 1,
                    ..Default::default()
                },
                false,
                &CancellationToken::new(),
                "policy",
            )
            .unwrap();
        writer.join().unwrap();
        assert_eq!(result.output_gap_since_seq, Some(1));
        assert!(result.output.starts_with("next"));
        assert!(result.last_seq > 1);
    }

    #[tokio::test]
    async fn terminal_completion_is_retained_without_waiters() {
        let workspace = tempfile::tempdir().unwrap();
        let owner = TerminalOwner {
            workspace: workspace.path().to_owned(),
            session_id: None,
            acp_scope: false,
        };
        let params = TerminalStartParams {
            output: None,
            process_id: None,
            owner,
            command: Vec::new(),
            display_command: String::new(),
            description: String::new(),
            workdir: workspace.path().to_owned(),
            env: HashMap::new(),
            rows: 24,
            cols: 80,
            timeout_ms: None,
        };
        let (sender, _) = mpsc::sync_channel(1);
        let state = State::new("terminal".into(), &params, sender, None, None);
        state.finish(ProcessStatus::Exited, Some(0), "process_exit");
        let mut completed = state.subscribe_finished();
        tokio::time::timeout(Duration::from_millis(100), completed.wait_for(|done| *done))
            .await
            .expect("late subscriber wakes immediately")
            .unwrap();
    }

    #[tokio::test]
    async fn evicted_terminal_archives_queued_logs_final_screen_and_completion() {
        use agena_domain::{ComposerDocument, ComposerNode, ContentKind};
        use agena_storage::kernel::{
            BackgroundActivityKind, BackgroundActivityOutcome, EventPayload, RequestId, ToolStart,
        };

        let fixture = tempfile::tempdir().unwrap();
        let database = agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap();
        let session = database
            .ports
            .sessions
            .create_global(
                RequestId::new(),
                "Terminal archive".into(),
                Default::default(),
            )
            .await
            .unwrap()
            .value
            .id;
        let execution = database
            .ports
            .sessions
            .send(
                RequestId::new(),
                session,
                ComposerDocument(vec![ComposerNode::Text {
                    text: "Open terminal".into(),
                }]),
            )
            .await
            .unwrap()
            .value
            .id;
        let attempt = database
            .ports
            .executor
            .claim_next(RequestId::new(), session, execution)
            .await
            .unwrap()
            .value;
        let round = attempt
            .begin_current_round(RequestId::new())
            .await
            .unwrap()
            .value;
        let tool = round
            .begin_tool(
                RequestId::new(),
                ToolStart {
                    call_id: "terminal-archive".into(),
                    name: "shell.open".into(),
                    input: serde_json::json!({}),
                },
            )
            .await
            .unwrap()
            .value;
        round.finish(RequestId::new(), None, true).await.unwrap();
        let output = crate::tool::ToolOutputStreams::begin_activity(
            &tool,
            BackgroundActivityKind::Terminal,
            "Archive test".into(),
            ContentKind::Terminal,
        )
        .await
        .unwrap();
        output.register_external_launch().unwrap();
        let params = TerminalStartParams {
            output: Some(output),
            process_id: None,
            owner: TerminalOwner {
                workspace: fixture.path().to_owned(),
                session_id: Some(session.get()),
                acp_scope: false,
            },
            command: Vec::new(),
            display_command: String::new(),
            description: String::new(),
            workdir: fixture.path().to_owned(),
            env: HashMap::new(),
            rows: 24,
            cols: 80,
            timeout_ms: None,
        };
        let (sender, _) = mpsc::sync_channel(1);
        let state = Arc::new(State::new("evicted".into(), &params, sender, None, None));
        state.start_archive(&tokio::runtime::Handle::current());
        state.append(b"final screen and log");
        state.finish(ProcessStatus::Exited, Some(0), "process_exit");
        // A completed terminal can be evicted before its archive task is polled.
        drop(state);

        let reader = &database.ports.reader;
        let detail = reader.tool(session, tool.id()).await.unwrap();
        let activity_id = detail.activities[0];
        let activity = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let activity = reader.activity(session, activity_id).await.unwrap();
                if activity.outcome.is_some() {
                    break activity;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();
        assert!(
            matches!(&activity.outcome, Some(BackgroundActivityOutcome::Succeeded { value })
            if value["completion_reason"] == "process_exit" && value["exit_code"] == 0)
        );
        let log = detail
            .outputs
            .iter()
            .find(|source| source.kind == ContentKind::Log)
            .unwrap();
        let log = reader.event_page(session, log.id, None, 8).await.unwrap();
        assert!(log.records.iter().any(
            |event| matches!(&event.payload, EventPayload::Log { text, .. }
            if text == "final screen and log")
        ));
        let screen = detail
            .outputs
            .iter()
            .find(|source| source.kind == ContentKind::Terminal)
            .unwrap();
        let screen = reader.event_snapshot(session, screen.id).await.unwrap();
        assert!(
            screen
                .terminal
                .as_ref()
                .unwrap()
                .cells
                .iter()
                .any(|cell| cell.text.contains("final screen and log"))
        );
        database.ports.clone().shutdown().await.unwrap();
    }

    #[test]
    fn changed_policy_rejects_terminal_input_before_sending_and_preserves_cleanup_ownership() {
        let registry = TerminalRegistry::default();
        let owner = TerminalOwner {
            workspace: std::env::temp_dir(),
            session_id: Some(42),
            acp_scope: false,
        };
        let params = TerminalStartParams {
            output: None,
            process_id: Some("policy-test".into()),
            owner: owner.clone(),
            command: vec!["shell".into()],
            display_command: "shell".into(),
            description: String::new(),
            workdir: std::env::temp_dir(),
            env: HashMap::new(),
            rows: 24,
            cols: 80,
            timeout_ms: None,
        };
        let (sender, receiver) = mpsc::sync_channel(8);
        let state = Arc::new(State::new(
            "policy-test".into(),
            &params,
            sender,
            None,
            Some("old-policy".into()),
        ));
        lock(&registry.sessions).insert("policy-test".into(), state);
        let error = registry
            .write_with_output(
                "policy-test",
                &owner,
                "touch should-not-run\r",
                Default::default(),
                false,
                &CancellationToken::new(),
                "new-policy",
            )
            .unwrap_err();
        assert!(error.to_string().contains("permissions changed"));
        assert!(matches!(
            receiver.try_recv(),
            Err(mpsc::TryRecvError::Empty)
        ));
        assert!(registry.authorize("policy-test", &owner).is_ok());
        let replay = registry
            .start_cancellable_with_output(
                params,
                0,
                None,
                false,
                CancellationToken::new(),
                Some("new-policy".into()),
            )
            .unwrap_err();
        assert!(replay.to_string().contains("launch identity"));
    }
}
