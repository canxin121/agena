use super::*;
use crate::ProcessReadOptions;
use crate::process_output::{
    OutputCursor, OutputSelection, select_events, select_tail_events, text_budget,
};
use agena_domain::ProcessStream;
use agena_domain::text::json_escaped_prefix_end;
use chrono::Utc;
use std::{
    collections::VecDeque,
    sync::{
        Condvar,
        atomic::{AtomicU8, Ordering},
    },
};

pub(super) enum Control {
    Write(Vec<u8>),
    Resize(u16, u16),
    Interrupt,
}
pub(super) struct Request {
    pub control: Control,
    pub deadline: Instant,
    pub cancel: CancellationToken,
    pub reply: mpsc::SyncSender<Result<(), String>>,
}

struct ArchiveCompletion {
    summary: ProcessSummary,
    screen: agena_domain::TerminalSnapshot,
}

struct Archive {
    logs: tokio::sync::mpsc::Sender<String>,
    finished: Mutex<Option<tokio::sync::oneshot::Sender<ArchiveCompletion>>>,
    dropped_bytes: Arc<std::sync::atomic::AtomicU64>,
}

pub(super) struct State {
    pub id: String,
    pub owner: TerminalOwner,
    pub execution_policy: Option<String>,
    pub command: String,
    pub description: String,
    pub workdir: PathBuf,
    pub started_at_ms: i64,
    pub interaction: Mutex<()>,
    pub stopping: AtomicU8,
    output: Option<crate::tool::ToolOutputStreams>,
    archive: std::sync::OnceLock<Archive>,
    inner: Mutex<Inner>,
    changed: Condvar,
    finished_tx: tokio::sync::watch::Sender<bool>,
    controls: mpsc::SyncSender<Request>,
    listener: Option<Arc<dyn MonitorListener>>,
}

struct Inner {
    spawned: bool,
    status: ProcessStatus,
    exit_code: Option<i32>,
    reason: Option<String>,
    ended_at_ms: Option<i64>,
    last_output_at: Instant,
    events: VecDeque<ProcessEvent>,
    buffered_bytes: usize,
    seq: u64,
    cursor: OutputCursor,
    dropped_events: u64,
    dropped_bytes: u64,
    utf8: Vec<u8>,
    parser: vt100::Parser<super::protocol::Protocol>,
    osc_guard: super::osc_guard::OscGuard,
    screen_dirty: bool,
    emitted_screen: Option<(
        agena_storage::kernel::EventCursor,
        agena_domain::TerminalSnapshot,
    )>,
    last_snapshot_at: Instant,
    bytes_since_snapshot: usize,
    patches_since_snapshot: u32,
}

enum ScreenInput {
    Snapshot {
        screen: agena_domain::TerminalSnapshot,
    },
    Patch {
        base_cursor: agena_storage::kernel::EventCursor,
        screen: agena_domain::TerminalSnapshot,
        rows_changed: Vec<u16>,
    },
}

impl ScreenInput {
    fn byte_len(&self) -> usize {
        let screen = match self {
            Self::Snapshot { screen } | Self::Patch { screen, .. } => screen,
        };
        serde_json::to_vec(screen)
            .expect("terminal screen serializes")
            .len()
    }
}

impl State {
    /// Creates a new interactive terminal state initialized with `params` and virtual screen dimensions.
    pub fn new(
        id: String,
        params: &TerminalStartParams,
        controls: mpsc::SyncSender<Request>,
        listener: Option<Arc<dyn MonitorListener>>,
        execution_policy: Option<String>,
    ) -> Self {
        let (finished_tx, _finished_rx) = tokio::sync::watch::channel(false);
        Self {
            output: params.output.clone(),
            archive: std::sync::OnceLock::new(),
            id,
            owner: params.owner.clone(),
            execution_policy,
            command: params.display_command.clone(),
            description: params.description.clone(),
            workdir: params.workdir.clone(),
            started_at_ms: Utc::now().timestamp_millis(),
            interaction: Mutex::new(()),
            stopping: AtomicU8::new(0),
            controls,
            changed: Condvar::new(),
            finished_tx,
            listener,
            inner: Mutex::new(Inner {
                spawned: false,
                status: ProcessStatus::Running,
                exit_code: None,
                reason: None,
                ended_at_ms: None,
                last_output_at: Instant::now(),
                events: VecDeque::new(),
                buffered_bytes: 0,
                seq: 0,
                cursor: OutputCursor::default(),
                dropped_events: 0,
                dropped_bytes: 0,
                utf8: Vec::new(),
                parser: vt100::Parser::new_with_callbacks(
                    params.rows,
                    params.cols,
                    0,
                    super::protocol::Protocol::default(),
                ),
                osc_guard: super::osc_guard::OscGuard::default(),
                screen_dirty: true,
                emitted_screen: None,
                last_snapshot_at: Instant::now(),
                bytes_since_snapshot: 0,
                patches_since_snapshot: 0,
            }),
        }
    }

    /// Marks captured output as partial due to truncation or archive backpressure.
    pub fn mark_partial(&self, reason: &str) {
        if let Some(writer) = &self.output {
            writer.record_loss(agena_domain::ContentKind::Terminal, 0, reason);
        }
    }

    /// Returns `true` while the terminal process is still running.
    pub fn is_running(&self) -> bool {
        lock(&self.inner).status == ProcessStatus::Running
    }
    /// Returns `true` if `output` points to the same durable output streams attached to this terminal.
    pub fn output_matches(&self, output: &Option<crate::tool::ToolOutputStreams>) -> bool {
        self.output.as_ref() == output.as_ref()
    }
    /// Records that the terminal PTY process has been spawned and emits its initial summary state.
    pub fn mark_spawned(&self) {
        lock(&self.inner).spawned = true;
        self.changed.notify_all();
        self.notify_started();
    }

    /// Startup confirmation is independent of a call's output-yield budget.
    pub fn confirm_started(
        &self,
        cancel: &CancellationToken,
        cleanup_on_cancel: bool,
    ) -> Result<(), MonitorError> {
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut inner = lock(&self.inner);
        loop {
            if cancel.is_cancelled() || Instant::now() >= deadline {
                if cleanup_on_cancel {
                    self.stopping.store(2, Ordering::Release);
                }
                return Err(invalid(
                    "terminal launch cancelled or startup confirmation timed out",
                ));
            }
            if inner.spawned {
                return Ok(());
            }
            if inner.status != ProcessStatus::Running {
                return Err(invalid(format!(
                    "terminal {} could not start: {}",
                    self.id,
                    inner
                        .events
                        .back()
                        .map(|event| event.line.as_str())
                        .unwrap_or("terminal startup failed")
                )));
            }
            inner = self
                .changed
                .wait_timeout(inner, Duration::from_millis(50))
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
    }
    /// Returns the current `ProcessSummary` projection of this terminal.
    pub fn summary(&self) -> ProcessSummary {
        self.summary_locked(&lock(&self.inner))
    }

    fn summary_locked(&self, inner: &Inner) -> ProcessSummary {
        ProcessSummary {
            websocket: false,
            process_id: self.id.clone(),
            output_resource: self
                .output
                .as_ref()
                .map(crate::tool::ToolOutputStreams::reference),
            tty: true,
            command: self.command.clone(),
            description: self.description.clone(),
            status: inner.status,
            background: true,
            monitored: false,
            ready: false,
            started_at_ms: self.started_at_ms,
            ended_at_ms: inner.ended_at_ms,
            buffered_lines: inner.events.len() as u32,
            last_seq: inner.seq,
            dropped_lines: inner.dropped_events,
            exit_code: inner.exit_code,
            completion_reason: inner.reason.clone(),
            owner_session_id: self.owner.session_id,
            owner_acp_scope: self.owner.acp_scope,
        }
    }

    /// Appends raw PTY output bytes into the virtual terminal screen, ring buffer, and archive queue.
    pub fn append(&self, bytes: &[u8]) {
        let event = {
            let mut inner = lock(&self.inner);
            let screen_bytes = inner.osc_guard.filter(bytes);
            inner.parser.process(&screen_bytes);
            inner.screen_dirty = true;
            inner.utf8.extend_from_slice(bytes);
            // Decode invalid bytes lossily, but retain any incomplete trailing
            // code point even when an invalid byte preceded it in this chunk.
            let mut offset = 0;
            let mut text = String::new();
            while offset < inner.utf8.len() {
                match std::str::from_utf8(&inner.utf8[offset..]) {
                    Ok(valid) => {
                        text.push_str(valid);
                        offset = inner.utf8.len();
                    }
                    Err(error) => {
                        let valid_end = offset + error.valid_up_to();
                        text.push_str(
                            std::str::from_utf8(&inner.utf8[offset..valid_end])
                                .expect("validated UTF-8 prefix"),
                        );
                        offset = valid_end;
                        if let Some(length) = error.error_len() {
                            text.push('\u{fffd}');
                            offset += length;
                        } else {
                            break;
                        }
                    }
                }
            }
            inner.utf8.drain(..offset);
            if text.is_empty() {
                return;
            }
            Self::push(&mut inner, text)
        };
        self.publish_log(&event.line);
        self.changed.notify_all();
        if let Some(listener) = &self.listener {
            let summary = self.summary();
            self.observe(|| listener.on_event(&event, &summary));
        }
    }

    fn publish_log(&self, text: &str) {
        if let Some(archive) = self.archive.get()
            && let Err(error) = archive.logs.try_send(text.to_owned())
        {
            archive
                .dropped_bytes
                .fetch_add(error.into_inner().len() as u64, Ordering::Relaxed);
        }
    }

    /// Starts the background task that persists raw output and screen snapshots to durable streams.
    pub fn start_archive(self: &Arc<Self>, runtime: &tokio::runtime::Handle) {
        let Some(output) = self.output.clone() else {
            return;
        };
        let (logs, mut pending) = tokio::sync::mpsc::channel(128);
        let (finished, mut completion) = tokio::sync::oneshot::channel();
        let dropped_bytes = Arc::new(std::sync::atomic::AtomicU64::new(0));
        self.archive.get_or_init(|| Archive {
            logs,
            finished: Mutex::new(Some(finished)),
            dropped_bytes: Arc::clone(&dropped_bytes),
        });
        let state = Arc::downgrade(self);
        runtime.spawn(async move {
            let mut frames = tokio::time::interval(Duration::from_millis(50));
            frames.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let mut first_frame = true;
            let summary = loop {
                tokio::select! {
                    biased;
                    _ = frames.tick() => {
                        if let Some(state) = state.upgrade() {
                            state.publish_screen(first_frame);
                            first_frame = false;
                            Self::archive_loss(&output, &dropped_bytes);
                        } else {
                            // History eviction drops the live state. The
                            // completion and queued logs still belong to the activity.
                            break completion.await;
                        }
                    }
                    result = &mut completion => break result,
                    Some(text) = pending.recv() => Self::archive_log(&output, text).await,
                }
            };
            pending.close();
            while let Some(text) = pending.recv().await {
                Self::archive_log(&output, text).await;
            }
            Self::archive_loss(&output, &dropped_bytes);
            if let Ok(ArchiveCompletion { summary, screen }) = summary {
                let append = async {
                    loop {
                        match output
                            .append(agena_domain::ContentInput::Terminal {
                                screen: screen.clone(),
                            })
                            .await
                        {
                            Err(agena_storage::kernel::KernelError::Busy) => {
                                tokio::time::sleep(Duration::from_millis(10)).await
                            }
                            result => break result,
                        }
                    }
                };
                let failure = match tokio::time::timeout(Duration::from_secs(10), append).await {
                    Ok(Ok(())) => None,
                    Ok(Err(error)) => Some(error.to_string()),
                    Err(_) => Some("terminal final screen archive timed out".into()),
                };
                if let Some(reason) = failure {
                    output.record_loss(agena_domain::ContentKind::Terminal, 0, &reason);
                }
                output.finish_activity(&summary).await;
            }
        });
    }

    async fn archive_log(output: &crate::tool::ToolOutputStreams, text: String) {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(50);
        loop {
            match output.try_log(agena_domain::CommandOutputStream::Stdout, &text) {
                Ok(_) => return,
                Err(agena_storage::kernel::KernelError::Busy)
                    if tokio::time::Instant::now() < deadline =>
                {
                    tokio::time::sleep(Duration::from_millis(1)).await;
                }
                Err(error) => {
                    output.record_loss(
                        agena_domain::ContentKind::Log,
                        text.len(),
                        &error.to_string(),
                    );
                    return;
                }
            }
        }
    }

    fn archive_loss(
        output: &crate::tool::ToolOutputStreams,
        dropped: &std::sync::atomic::AtomicU64,
    ) {
        let bytes = dropped.swap(0, Ordering::Relaxed);
        if bytes != 0 {
            output.record_loss(
                agena_domain::ContentKind::Log,
                bytes as usize,
                "terminal archive queue was full",
            );
        }
    }

    fn push(inner: &mut Inner, line: String) -> ProcessEvent {
        inner.seq += 1;
        inner.last_output_at = Instant::now();
        let event = ProcessEvent {
            seq: inner.seq,
            stream: ProcessStream::Stdout,
            ts_ms: Utc::now().timestamp_millis(),
            line,
            chunk: true,
            notification: None,
            notification_seq: None,
        };
        inner.buffered_bytes += event.line.len();
        inner.events.push_back(event.clone());
        while inner.buffered_bytes > MAX_BUFFER_BYTES || inner.events.len() > MAX_BUFFER_EVENTS {
            if let Some(evicted) = inner.events.pop_front() {
                inner.buffered_bytes -= evicted.line.len();
                inner.dropped_bytes += evicted.line.len() as u64;
                inner.dropped_events += 1;
            }
        }
        event
    }

    /// Capture under the lock, then compute and serialize the frame in the
    /// archive worker while the PTY continues processing input and output.
    fn publish_screen(&self, force: bool) {
        let Some(writer) = &self.output else { return };
        let (snapshot, previous, force_snapshot, bytes_since_snapshot) = {
            let mut inner = lock(&self.inner);
            if !inner.screen_dirty && !force {
                return;
            }
            let snapshot = super::screen::snapshot(inner.parser.screen());
            inner.screen_dirty = false;
            if inner
                .emitted_screen
                .as_ref()
                .is_some_and(|(_, previous)| previous == &snapshot)
                && !force
            {
                return;
            }
            let force_snapshot = force
                || inner.last_snapshot_at.elapsed() >= Duration::from_secs(1)
                || inner.patches_since_snapshot >= 31;
            (
                snapshot,
                inner.emitted_screen.clone(),
                force_snapshot,
                inner.bytes_since_snapshot,
            )
        };

        let mut is_snapshot = true;
        let mut patch_bytes = 0;
        let mut payload = ScreenInput::Snapshot {
            screen: snapshot.clone(),
        };
        if let Some((base_cursor, previous)) = previous
            && !force_snapshot
            && (previous.rows, previous.cols, previous.alternate_screen)
                == (snapshot.rows, snapshot.cols, snapshot.alternate_screen)
        {
            let mut previous_rows =
                std::collections::BTreeMap::<u16, Vec<&agena_domain::TerminalCellRun>>::new();
            let mut next_rows =
                std::collections::BTreeMap::<u16, Vec<&agena_domain::TerminalCellRun>>::new();
            for run in &previous.cells {
                previous_rows.entry(run.row).or_default().push(run);
            }
            for run in &snapshot.cells {
                next_rows.entry(run.row).or_default().push(run);
            }
            let rows_changed = (0..snapshot.rows)
                .filter(|row| previous_rows.get(row) != next_rows.get(row))
                .collect::<Vec<_>>();
            let mut patch = snapshot.clone();
            patch.cells.retain(|run| rows_changed.contains(&run.row));
            let candidate = ScreenInput::Patch {
                base_cursor,
                screen: patch,
                rows_changed,
            };
            patch_bytes = candidate.byte_len();
            if bytes_since_snapshot.saturating_add(patch_bytes) < 64 * 1024 {
                payload = candidate;
                is_snapshot = false;
            }
        }
        match match payload {
            ScreenInput::Snapshot { screen } => writer.try_snapshot(screen),
            ScreenInput::Patch {
                base_cursor,
                screen,
                rows_changed,
            } => writer.try_patch(base_cursor, screen, rows_changed),
        } {
            Ok(cursor) => {
                let mut inner = lock(&self.inner);
                inner.emitted_screen = Some((cursor, snapshot));
                if is_snapshot {
                    inner.last_snapshot_at = Instant::now();
                    inner.bytes_since_snapshot = 0;
                    inner.patches_since_snapshot = 0;
                } else {
                    inner.bytes_since_snapshot += patch_bytes;
                    inner.patches_since_snapshot += 1;
                }
            }
            Err(agena_storage::kernel::KernelError::Busy) => {
                // Retain the last admitted base and retry even if no more PTY
                // bytes arrive. No screen was lost while it remains dirty.
                lock(&self.inner).screen_dirty = true;
            }
            Err(error) => {
                let mut inner = lock(&self.inner);
                inner.emitted_screen = None;
                inner.screen_dirty = true;
                drop(inner);
                writer.record_loss(agena_domain::ContentKind::Terminal, 0, &error.to_string());
            }
        }
    }

    /// Drains pending virtual-terminal protocol query replies to write back to the PTY.
    pub fn take_protocol_replies(&self) -> Result<Vec<u8>, &'static str> {
        lock(&self.inner).parser.callbacks_mut().take()
    }

    /// Resizes the virtual terminal emulator screen to `(rows, cols)`.
    pub fn resize_screen(&self, rows: u16, cols: u16) {
        {
            let mut inner = lock(&self.inner);
            inner.parser.screen_mut().set_size(rows, cols);
            inner.screen_dirty = true;
        }
        self.changed.notify_all();
    }

    /// Transitions this terminal into a final `ProcessStatus` and notifies waiters.
    pub fn finish(&self, status: ProcessStatus, exit_code: Option<i32>, reason: &str) {
        let final_text = {
            let mut inner = lock(&self.inner);
            if inner.status != ProcessStatus::Running {
                return;
            }
            let final_text = if !inner.utf8.is_empty() {
                let final_text = String::from_utf8_lossy(&inner.utf8).into_owned();
                inner.utf8.clear();
                Self::push(&mut inner, final_text.clone());
                Some(final_text)
            } else {
                None
            };
            inner.status = status;
            inner.exit_code = exit_code;
            inner.reason = Some(reason.to_owned());
            inner.ended_at_ms = Some(Utc::now().timestamp_millis());
            final_text
        };
        if let Some(text) = final_text {
            self.publish_log(&text);
        }
        if let Some(archive) = self.archive.get()
            && let Some(finished) = lock(&archive.finished).take()
        {
            let inner = lock(&self.inner);
            let _ = finished.send(ArchiveCompletion {
                summary: self.summary_locked(&inner),
                screen: super::screen::snapshot(inner.parser.screen()),
            });
        }
        self.finished_tx.send_replace(true);
        self.changed.notify_all();
        if let Some(listener) = &self.listener {
            let summary = self.summary();
            self.observe(|| listener.on_finished(&summary));
        }
    }

    /// Returns a watch receiver that becomes `true` once the terminal exits.
    pub fn subscribe_finished(&self) -> tokio::sync::watch::Receiver<bool> {
        self.finished_tx.subscribe()
    }

    /// Collects a `TerminalWaitSnapshot` with the current screen and retained events.
    pub fn collect_wait_snapshot(
        &self,
        requested_wake: crate::ShellWakeReason,
        max_output_bytes: Option<u32>,
        include_screen: bool,
        waited_ms: u64,
    ) -> TerminalWaitSnapshot {
        let mut inner = lock(&self.inner);
        let slice = select_tail_events(
            inner.events.iter(),
            inner.cursor,
            inner.seq,
            text_budget(max_output_bytes, include_screen),
            false,
        );
        inner.cursor = slice.cursor;
        let summary = self.summary_locked(&inner);
        let idle_ms = inner.last_output_at.elapsed().as_millis() as u64;
        let now_ms = Utc::now().timestamp_millis();
        let elapsed_ms = summary
            .ended_at_ms
            .unwrap_or(now_ms)
            .saturating_sub(self.started_at_ms)
            .max(0) as u64;
        let screen = inner.parser.screen();
        let (rows, cols) = screen.size();
        let (cursor_row, cursor_col) = screen.cursor_position();
        let mut text = if include_screen {
            screen.contents()
        } else {
            String::new()
        };
        let screen_end = json_escaped_prefix_end(&text, text_budget(max_output_bytes, true));
        let truncated = screen_end < text.len();
        text.truncate(screen_end);
        let dropped_bytes = inner.dropped_bytes;
        let cursor_visible = !screen.hide_cursor();
        let alternate_screen = screen.alternate_screen();
        let bracketed_paste = screen.bracketed_paste();
        let application_cursor = screen.application_cursor();
        drop(inner);

        let wake_reason = if summary.status != ProcessStatus::Running {
            crate::ShellWakeReason::Exited
        } else {
            requested_wake
        };
        TerminalWaitSnapshot {
            read: TerminalRead {
                summary,
                events: slice.events,
                output: slice.output,
                last_seq: slice.cursor.seq,
                next_event_offset: slice.cursor.offset,
                has_more: false,
                dropped_bytes,
                output_gap_since_seq: None,
                screen: TerminalScreen {
                    rows,
                    cols,
                    cursor_row,
                    cursor_col: cursor_col.min(cols.saturating_sub(1)),
                    cursor_visible,
                    alternate_screen,
                    bracketed_paste,
                    application_cursor,
                    text,
                    truncated,
                },
            },
            wake_reason,
            waited_ms,
            elapsed_ms,
            idle_ms,
            omitted_events: slice.omitted_events,
            total_unread_events: slice.total_unread_events,
            recovery_since_seq: slice.recovery_cursor.map(|cursor| cursor.seq),
            recovery_event_offset: slice.recovery_cursor.map_or(0, |cursor| cursor.offset),
        }
    }

    /// Notifies the attached `MonitorListener` that this terminal has started.
    pub fn notify_started(&self) {
        if let Some(listener) = &self.listener {
            let summary = self.summary();
            self.observe(|| listener.on_started(&summary));
        }
    }

    fn observe(&self, callback: impl FnOnce()) {
        if std::panic::catch_unwind(std::panic::AssertUnwindSafe(callback)).is_err() {
            tracing::error!(process_id = %self.id, "terminal lifecycle observer panicked");
        }
    }

    /// Reads the terminal's current screen and events using default read options.
    pub fn read(
        &self,
        since: Option<u64>,
        wait_ms: u64,
        limit: Option<u32>,
    ) -> Result<TerminalRead, MonitorError> {
        self.read_cancellable(since, wait_ms, limit, &CancellationToken::new())
    }

    /// Reads the terminal's current screen and events with cancellation support.
    pub fn read_cancellable(
        &self,
        since: Option<u64>,
        wait_ms: u64,
        limit: Option<u32>,
        cancel: &CancellationToken,
    ) -> Result<TerminalRead, MonitorError> {
        let _interaction = call::interaction(&self.interaction, cancel)?;
        self.read_locked_cancellable(since, wait_ms, limit, cancel)
    }

    /// Reads the terminal using explicit `ProcessReadOptions` and cancellation support.
    pub fn read_options_cancellable(
        &self,
        options: ProcessReadOptions,
        include_screen: bool,
        cancel: &CancellationToken,
    ) -> Result<TerminalRead, MonitorError> {
        let _interaction = call::interaction(&self.interaction, cancel)?;
        self.read_options_locked(options, include_screen, cancel)
    }

    /// Validates cursor bounds encoded inside `ProcessReadOptions` against retained events.
    pub fn validate_options_cursor(
        &self,
        options: &ProcessReadOptions,
    ) -> Result<(), MonitorError> {
        crate::process_output::validate_cursor(options.since_seq, options.event_offset)?;
        self.validate_cursor(options.since_seq)?;
        if options.event_offset != 0 {
            let inner = lock(&self.inner);
            let seq = options.since_seq.expect("validated cursor");
            if let Some(event) = inner
                .events
                .iter()
                .find(|event| event.seq == seq.saturating_add(1))
            {
                let offset = options.event_offset as usize;
                if offset > event.line.len() || !event.line.is_char_boundary(offset) {
                    return Err(invalid("event_offset is outside the event or splits UTF-8"));
                }
            } else if seq == inner.seq {
                return Err(invalid("event_offset requires an existing event"));
            }
        }
        Ok(())
    }

    /// Validates that an optional `since` sequence cursor is still within the retained window.
    pub fn validate_cursor(&self, since: Option<u64>) -> Result<(), MonitorError> {
        if since.is_some_and(|seq| seq > lock(&self.inner).seq) {
            Err(invalid("output cursor is ahead of this terminal"))
        } else {
            Ok(())
        }
    }

    /// Reads terminal state while already holding the inner lock, honoring cancellation.
    pub fn read_locked_cancellable(
        &self,
        since: Option<u64>,
        wait_ms: u64,
        limit: Option<u32>,
        cancel: &CancellationToken,
    ) -> Result<TerminalRead, MonitorError> {
        self.read_selected_locked(
            ProcessReadOptions {
                since_seq: since,
                wait_ms,
                limit,
                ..Default::default()
            },
            true,
            cancel,
            OutputSelection::WholeEvents,
        )
    }

    /// Reads terminal state with explicit `ProcessReadOptions` while holding the inner lock.
    pub fn read_options_locked(
        &self,
        options: ProcessReadOptions,
        include_screen: bool,
        cancel: &CancellationToken,
    ) -> Result<TerminalRead, MonitorError> {
        self.read_selected_locked(options, include_screen, cancel, OutputSelection::Resumable)
    }

    /// Reads selected terminal output streams while holding the inner lock.
    pub fn read_selected_locked(
        &self,
        options: ProcessReadOptions,
        include_screen: bool,
        cancel: &CancellationToken,
        selection: OutputSelection,
    ) -> Result<TerminalRead, MonitorError> {
        self.read_output(options, include_screen, cancel, selection, false)
    }

    /// Waits briefly after a write for screen updates and returns the resulting `TerminalRead`.
    pub fn read_after_write(
        &self,
        options: ProcessReadOptions,
        include_screen: bool,
        cancel: &CancellationToken,
        selection: OutputSelection,
    ) -> Result<TerminalRead, MonitorError> {
        self.read_output(options, include_screen, cancel, selection, true)
    }

    fn read_output(
        &self,
        options: ProcessReadOptions,
        include_screen: bool,
        cancel: &CancellationToken,
        selection: OutputSelection,
        acknowledged: bool,
    ) -> Result<TerminalRead, MonitorError> {
        let ProcessReadOptions {
            since_seq: since,
            event_offset,
            wait_ms,
            limit,
            max_output_bytes,
        } = options;
        crate::process_output::validate_cursor(since, event_offset)?;
        if !acknowledged {
            call::check(cancel)?;
        }
        validate_wait(wait_ms)?;
        let deadline = Instant::now() + Duration::from_millis(wait_ms);
        let mut inner = lock(&self.inner);
        let cursor = since
            .map(|seq| OutputCursor {
                seq,
                offset: event_offset,
            })
            .unwrap_or(inner.cursor);
        let since_seq = cursor.seq;
        if since_seq > inner.seq {
            return Err(invalid("output cursor is ahead of this terminal"));
        }
        while inner.seq <= since_seq && inner.status == ProcessStatus::Running && wait_ms > 0 {
            if cancel.is_cancelled() {
                break;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break;
            }
            inner = self
                .changed
                .wait_timeout(inner, remaining.min(Duration::from_millis(50)))
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        // Coalesce a short burst (for example echo + REPL response), bounded
        // by the original deadline. This is not an idle-completion heuristic.
        if !cancel.is_cancelled() && inner.status == ProcessStatus::Running && inner.seq > since_seq
        {
            let remaining = deadline
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(20));
            if !remaining.is_zero() {
                inner = self
                    .changed
                    .wait_timeout(inner, remaining)
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .0;
            }
        }
        if !acknowledged {
            call::check(cancel)?;
        }
        let oldest = crate::process_output::oldest_cursor(
            inner.events.front().map(|event| event.seq),
            inner.seq,
        );
        let gap = acknowledged && cursor.seq < oldest.seq;
        let slice = select_events(
            inner.events.iter(),
            if gap { oldest } else { cursor },
            inner.seq,
            limit.unwrap_or(200).clamp(1, 2000) as usize,
            text_budget(max_output_bytes, include_screen),
            false,
            since.is_some(),
            selection,
        )?;
        if since.is_none() {
            inner.cursor = slice.cursor;
        }
        let screen = inner.parser.screen();
        let (rows, cols) = screen.size();
        let (cursor_row, cursor_col) = screen.cursor_position();
        let mut text = if include_screen {
            screen.contents()
        } else {
            String::new()
        };
        let screen_end = json_escaped_prefix_end(&text, text_budget(max_output_bytes, true));
        let truncated = screen_end < text.len();
        text.truncate(screen_end);
        Ok(TerminalRead {
            summary: self.summary_locked(&inner),
            events: slice.events,
            output: slice.output,
            last_seq: slice.cursor.seq,
            next_event_offset: slice.cursor.offset,
            has_more: slice.has_more,
            dropped_bytes: inner.dropped_bytes,
            output_gap_since_seq: gap.then_some(oldest.seq),
            screen: TerminalScreen {
                rows,
                cols,
                cursor_row,
                cursor_col: cursor_col.min(cols.saturating_sub(1)),
                cursor_visible: !screen.hide_cursor(),
                alternate_screen: screen.alternate_screen(),
                bracketed_paste: screen.bracketed_paste(),
                application_cursor: screen.application_cursor(),
                text,
                truncated,
            },
        })
    }

    /// Acquires the terminal control handle while honoring cancellation.
    pub fn control_cancellable(
        &self,
        control: Control,
        cancel: &CancellationToken,
    ) -> Result<(), MonitorError> {
        call::check(cancel)?;
        if !self.is_running() || self.stopping.load(Ordering::Acquire) != 0 {
            return Err(invalid(
                "terminal has exited or is stopping; start a new terminal",
            ));
        }
        let (reply, result) = mpsc::sync_channel(1);
        let deadline = Instant::now() + Duration::from_secs(2);
        self.controls
            .try_send(Request {
                control,
                deadline,
                cancel: cancel.clone(),
                reply,
            })
            .map_err(|_| invalid("terminal control channel is unavailable"))?;
        match result.recv_timeout(Duration::from_secs(3)) {
            Ok(Ok(())) => Ok(()),
            Ok(Err(error)) => Err(invalid(error)),
            Err(_) => {
                self.request_stop(true);
                Err(invalid(
                    "terminal input acknowledgement was lost; termination requested to prevent ambiguous retries",
                ))
            }
        }
    }

    /// Records a stop request (`force` for SIGKILL vs graceful shutdown) on this terminal.
    pub fn request_stop(&self, force: bool) {
        self.stopping
            .fetch_max(if force { 2 } else { 1 }, Ordering::AcqRel);
        self.changed.notify_all();
    }

    /// Sends a stop signal to the underlying PTY process.
    pub fn stop(&self, force: bool) -> Result<(), MonitorError> {
        self.request_stop(force);
        let deadline = Instant::now() + Duration::from_secs(4);
        let mut inner = lock(&self.inner);
        while inner.status == ProcessStatus::Running {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err(invalid(
                    "terminal cleanup has not completed; termination remains requested",
                ));
            }
            inner = self
                .changed
                .wait_timeout(inner, remaining)
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .0;
        }
        if inner.reason.as_deref() == Some("cleanup_failed") {
            return Err(invalid(
                "terminal process cleanup failed; inspect shell.read",
            ));
        }
        Ok(())
    }
}
