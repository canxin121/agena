//! One mutable watch per process. Capture is independent of notification policy.
use super::*;
use std::hash::{Hash, Hasher};

#[derive(Debug)]
pub(super) struct WatchState {
    pub policy: Option<ShellWatchPolicy>,
    pub revision: u64,
    pub since_seq: u64,
    pub ready: bool,
    pub outcome: u8,
    pub split_records: u64,
    pub(super) configured_at: Instant,
    ready_pattern: Option<Regex>,
    include: Option<Regex>,
    success: Option<Regex>,
    failure: Option<Regex>,
    notified: bool,
    last_notification: Option<Instant>,
    last_fingerprint: Option<u64>,
    pending: Option<(ProcessEvent, u64)>,
}

impl WatchState {
    /// Compiles an optional `ShellWatchPolicy` into regex matchers starting after `since_seq`.
    pub fn compile(policy: Option<ShellWatchPolicy>, since_seq: u64) -> Result<Self, MonitorError> {
        let pattern = |value: Option<&String>| -> Result<Option<Regex>, MonitorError> {
            value
                .map(|value| {
                    if value.is_empty() || value.chars().count() > 16384 {
                        return Err(MonitorError::Invalid(
                            "watch patterns must have 1–16384 characters".into(),
                        ));
                    }
                    let expression = match policy.as_ref().map(|policy| policy.pattern_kind) {
                        Some(ShellMonitorPatternKind::Literal) => regex::escape(value),
                        _ => value.clone(),
                    };
                    Regex::new(&expression).map_err(MonitorError::from)
                })
                .transpose()
        };
        if policy.as_ref().is_some_and(|policy| {
            policy
                .quiet_period_ms
                .is_some_and(|ms| ms == 0 || ms > 3_600_000)
                || policy
                    .notification_interval_ms
                    .is_some_and(|ms| !(1_000..=3_600_000).contains(&ms))
        }) {
            return Err(MonitorError::Invalid(
                "invalid quiet period or notification interval".into(),
            ));
        }
        Ok(Self {
            ready_pattern: pattern(
                policy
                    .as_ref()
                    .and_then(|policy| policy.ready_pattern.as_ref()),
            )?,
            include: pattern(
                policy
                    .as_ref()
                    .and_then(|policy| policy.include_pattern.as_ref()),
            )?,
            success: pattern(
                policy
                    .as_ref()
                    .and_then(|policy| policy.success_pattern.as_ref()),
            )?,
            failure: pattern(
                policy
                    .as_ref()
                    .and_then(|policy| policy.failure_pattern.as_ref()),
            )?,
            policy,
            revision: 0,
            since_seq,
            ready: false,
            outcome: 0,
            split_records: 0,
            configured_at: Instant::now(),
            notified: false,
            last_notification: None,
            last_fingerprint: None,
            pending: None,
        })
    }

    fn observe(
        &mut self,
        event: &ProcessEvent,
        line: &str,
        complete: bool,
        split: bool,
    ) -> (Option<&'static str>, bool) {
        let Some(policy) = &self.policy else {
            return (None, false);
        };
        if event.seq <= self.since_seq {
            return (None, false);
        }
        let previous = self.outcome;
        if complete
            && !split
            && self
                .failure
                .as_ref()
                .is_some_and(|pattern| pattern.is_match(line))
        {
            self.outcome = 2;
        } else if complete
            && !split
            && self
                .success
                .as_ref()
                .is_some_and(|pattern| pattern.is_match(line))
        {
            self.outcome = self.outcome.max(1);
        }
        // A matching terminal condition produces the final completion notice.
        // Never announce a failed or deliberately stopped command as ready.
        if self.outcome != 0 {
            return (None, self.outcome != previous);
        }
        if !self.ready
            && self
                .ready_pattern
                .as_ref()
                .is_some_and(|pattern| pattern.is_match(line))
        {
            self.ready = true;
            return (Some("ready"), false);
        }
        if !complete
            || !self
                .include
                .as_ref()
                .is_some_and(|pattern| pattern.is_match(line))
        {
            return (None, false);
        }
        if policy.notifications == ShellWatchNotifications::Once && self.notified {
            return (None, false);
        }
        let mut hash = std::collections::hash_map::DefaultHasher::new();
        event.stream.to_string().hash(&mut hash);
        line.hash(&mut hash);
        let fingerprint = hash.finish();
        if self.last_fingerprint == Some(fingerprint) {
            // The latest state returned to the last delivered match before
            // the interval elapsed; discard a superseded pending change.
            return (None, self.pending.take().is_some());
        }
        let now = Instant::now();
        let interval = Duration::from_millis(policy.notification_interval_ms.unwrap_or(30_000));
        if self
            .last_notification
            .is_some_and(|last| now.duration_since(last) < interval)
        {
            if self
                .pending
                .as_ref()
                .is_some_and(|(_, hash)| *hash == fingerprint)
            {
                return (None, false);
            }
            let mut pending = event.clone();
            pending.line = notification_preview(line, split);
            self.pending = Some((pending, fingerprint));
            return (None, true);
        }
        self.notified = true;
        self.last_notification = Some(now);
        self.last_fingerprint = Some(fingerprint);
        self.pending = None;
        (Some("match"), false)
    }
}

#[derive(Default)]
pub(super) struct OutputMatcher {
    revision: u64,
    pending: String,
    record_bytes: usize,
    last: Option<ProcessEvent>,
}

impl OutputMatcher {
    /// Creates an output matcher initialized after a ring-buffer replay gap.
    pub fn after_replay_gap() -> Self {
        // A retained chunk may begin in the middle of an overflowed record.
        // Its next newline restores a known boundary for this stream.
        Self {
            record_bytes: READER_LINE_BYTE_CAP + 1,
            ..Self::default()
        }
    }

    /// Feeds a process output event into the matcher and updates watch triggers on `state`.
    pub fn push(&mut self, state: &MonitorState, event: &ProcessEvent) {
        let (revision, enabled, since_seq) = {
            let watch = state.watch.lock();
            (watch.revision, watch.policy.is_some(), watch.since_seq)
        };
        let enabled = enabled && event.seq > since_seq;
        if self.revision != revision || !enabled {
            self.pending.clear();
            self.revision = revision;
        }
        self.last = enabled.then(|| event.clone());
        for part in event.line.split_inclusive('\n') {
            let complete = part.ends_with('\n');
            let was_split = self.record_bytes > READER_LINE_BYTE_CAP;
            self.record_bytes = self
                .record_bytes
                .saturating_add(part.len() - usize::from(complete));
            let split = self.record_bytes > READER_LINE_BYTE_CAP;
            if enabled {
                self.pending.push_str(part);
                if split && !was_split {
                    let mut watch = state.watch.lock();
                    if watch.revision == self.revision {
                        watch.split_records = watch.split_records.saturating_add(1);
                    }
                }
                // A service may report readiness without a newline. Terminal
                // conditions require an entire record, even after a buffer split.
                let flush = complete || self.pending.len() > READER_LINE_BYTE_CAP;
                self.publish(
                    state,
                    event,
                    self.pending.trim_end_matches(['\r', '\n']),
                    flush,
                    split,
                );
                if flush {
                    self.pending.clear();
                }
            }
            if complete {
                self.record_bytes = 0;
            }
        }
    }

    fn publish(
        &self,
        state: &MonitorState,
        event: &ProcessEvent,
        line: &str,
        complete: bool,
        split: bool,
    ) {
        let (notification, changed) = {
            let mut watch = state.watch.lock();
            if watch.revision != self.revision {
                return;
            }
            watch.observe(event, line, complete, split)
        };
        if changed {
            state.watch_changed.notify_waiters();
        }
        if let Some(kind) = notification {
            let mut event = event.clone();
            event.line = notification_preview(line, split);
            emit_notification(state, event, kind, self.revision);
        }
    }

    /// Flushes any trailing unterminated line buffered in the matcher when the process exits.
    pub fn finish(&mut self, state: &MonitorState) {
        if let Some(last) = &self.last
            && !self.pending.is_empty()
        {
            self.publish(
                state,
                last,
                &self.pending,
                true,
                self.record_bytes > READER_LINE_BYTE_CAP,
            );
        }
        self.pending.clear();
        self.record_bytes = 0;
        self.last = None;
    }
}

fn notification_preview(line: &str, split: bool) -> String {
    if split {
        format!("{line}\n[watch output record split; use shell.read for the raw text]")
    } else {
        line.to_owned()
    }
}

fn emit_notification(state: &MonitorState, mut event: ProcessEvent, kind: &str, revision: u64) {
    // Assign and publish together. A delayed stdout observer cannot arrive
    // after a newer stderr notification has already advanced durable delivery.
    let _delivery = state.notification_delivery.lock();
    {
        let watch = state.watch.lock();
        // A terminal match in the other stream may have won after observe()
        // selected this notification but before it acquired delivery.
        if watch.revision != revision || watch.outcome != 0 {
            return;
        }
    }
    // A fast process may be draining its final READY record after it already
    // exited. Report final completion instead of waking the AI to use a
    // service whose termination has already been committed.
    if kind == "ready" && state.inner.lock().ending {
        return;
    }
    if let Some(listener) = &state.listener {
        event.notification = Some(kind.into());
        event.notification_seq = Some(state.notification_seq.fetch_add(1, Ordering::AcqRel) + 1);
        listener.on_event(&event, &state.snapshot());
    }
}

pub(super) fn flush_pending(state: &MonitorState) {
    let next = {
        let mut watch = state.watch.lock();
        if watch.outcome != 0 {
            watch.pending = None;
            return;
        }
        watch.pending.take().map(|(event, hash)| {
            watch.last_fingerprint = Some(hash);
            watch.last_notification = Some(Instant::now());
            (event, watch.revision)
        })
    };
    if let Some((event, revision)) = next {
        emit_notification(state, event, "match", revision);
    }
}

pub(super) async fn deliver_notifications(state: Arc<MonitorState>) {
    loop {
        let changed = state.watch_changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        let remaining = {
            let watch = state.watch.lock();
            if watch.pending.is_some() && watch.outcome == 0 {
                Some(
                    Duration::from_millis(
                        watch
                            .policy
                            .as_ref()
                            .and_then(|policy| policy.notification_interval_ms)
                            .unwrap_or(30_000),
                    )
                    .saturating_sub(
                        watch
                            .last_notification
                            .map_or(Duration::ZERO, |last| last.elapsed()),
                    ),
                )
            } else {
                None
            }
        };
        match remaining {
            None => changed.await,
            Some(remaining) if remaining.is_zero() => flush_pending(&state),
            Some(remaining) => tokio::select! {
                _ = changed => {},
                _ = tokio::time::sleep(remaining) => {},
            },
        }
    }
}

pub(super) async fn wait_for_condition(state: &MonitorState) -> (PatternOutcome, u64) {
    loop {
        let changed = state.watch_changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        let outcome = {
            let watch = state.watch.lock();
            (watch.outcome, watch.revision)
        };
        match outcome {
            (2, revision) => return (PatternOutcome::Failure, revision),
            (1, revision) => return (PatternOutcome::Success, revision),
            _ => {}
        }
        changed.await;
    }
}

pub(super) async fn wait_for_quiet(state: &MonitorState) -> u64 {
    loop {
        let changed = state.watch_changed.notified();
        tokio::pin!(changed);
        changed.as_mut().enable();
        let quiet = {
            let watch = state.watch.lock();
            watch
                .policy
                .as_ref()
                .and_then(|policy| policy.quiet_period_ms)
                .map(|ms| {
                    (
                        Duration::from_millis(ms),
                        watch.configured_at,
                        watch.revision,
                    )
                })
        };
        let Some((period, configured, revision)) = quiet else {
            changed.await;
            continue;
        };
        let last = (*state.last_activity.lock()).max(configured);
        let remaining = period.saturating_sub(last.elapsed());
        if remaining.is_zero() {
            return revision;
        }
        tokio::select! {
            _ = changed => {},
            _ = tokio::time::sleep(remaining) => {},
        }
    }
}
