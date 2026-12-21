use std::{
    collections::HashSet,
    time::{Duration, SystemTime},
};

use serde_json::Value;
use tokio::time::{self, Instant};

use super::{AppError, mcp, protocol::ActivitySnapshot};

const DEFAULT_SECONDS: u64 = 600;
const SLEEP_SLICE: Duration = Duration::from_secs(60);
const HOST_SLEEP_TOLERANCE: Duration = Duration::from_secs(10);
const MAX_TRACKED_FOREGROUND_TOOLS: usize = 256;
const MAX_FOREGROUND_TOOL_PAUSE: Duration = Duration::from_secs(900);

pub(super) struct PromptIdle {
    interval: Duration,
    sleep_slice: Duration,
    host_sleep_tolerance: Duration,
    max_foreground_tool_pause: Duration,
    explicit_override: bool,
    last_progress: Instant,
    state: ActivitySnapshot,
    active_foreground_tools: HashSet<String>,
    daemon_tool_ids: HashSet<String>,
    foreground_tool_pause_started: Option<Instant>,
    mcp: Option<mcp::ToolProgress>,
}

impl PromptIdle {
    pub(super) fn after_send(mcp: Option<mcp::ToolProgress>) -> Self {
        let override_secs = std::env::var("AGENA_ACP_PROMPT_IDLE_TIMEOUT_SECS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|seconds| (1..=86_400).contains(seconds));
        let mut idle = Self::new(
            Duration::from_secs(override_secs.unwrap_or(DEFAULT_SECONDS)),
            mcp,
        );
        idle.explicit_override = override_secs.is_some();
        idle
    }

    pub(super) fn new(interval: Duration, mcp: Option<mcp::ToolProgress>) -> Self {
        Self {
            interval,
            sleep_slice: SLEEP_SLICE,
            host_sleep_tolerance: HOST_SLEEP_TOLERANCE,
            max_foreground_tool_pause: MAX_FOREGROUND_TOOL_PAUSE,
            explicit_override: false,
            last_progress: Instant::now(),
            state: ActivitySnapshot::default(),
            active_foreground_tools: HashSet::new(),
            daemon_tool_ids: HashSet::new(),
            foreground_tool_pause_started: None,
            mcp,
        }
    }

    pub(super) fn has_explicit_override(&self) -> bool {
        self.explicit_override
    }

    #[cfg(test)]
    pub(super) fn has_active_foreground_tools(&self) -> bool {
        if self.active_foreground_tools.is_empty() {
            return false;
        }
        self.foreground_tool_pause_started
            .is_some_and(|started| started.elapsed() < self.max_foreground_tool_pause)
    }

    fn foreground_tool_pause_deadline(&self) -> Option<Instant> {
        if self.active_foreground_tools.is_empty() {
            return None;
        }
        self.foreground_tool_pause_started
            .map(|started| started + self.max_foreground_tool_pause)
    }

    pub(super) fn record(&mut self) {
        self.last_progress = Instant::now();
    }

    pub(super) fn observe_update(&mut self, root: bool, update: &Value) -> bool {
        if root
            && matches!(
                update["sessionUpdate"].as_str(),
                Some("tool_call" | "tool_call_update")
            )
            && let Some(tool_call_id) = update["toolCallId"]
                .as_str()
                .map(str::trim)
                .filter(|id| !id.is_empty())
        {
            if is_daemon_tool(update) {
                self.active_foreground_tools.remove(tool_call_id);
                if self.daemon_tool_ids.len() < MAX_TRACKED_FOREGROUND_TOOLS {
                    self.daemon_tool_ids.insert(tool_call_id.to_owned());
                }
                if self.active_foreground_tools.is_empty() {
                    self.foreground_tool_pause_started = None;
                }
            } else {
                match update["status"].as_str() {
                    Some("in_progress") => {
                        if !self.daemon_tool_ids.contains(tool_call_id) {
                            if self.active_foreground_tools.len() < MAX_TRACKED_FOREGROUND_TOOLS {
                                self.active_foreground_tools.insert(tool_call_id.to_owned());
                            }
                            self.foreground_tool_pause_started = Some(Instant::now());
                        }
                    }
                    Some("completed" | "failed" | "cancelled") => {
                        self.daemon_tool_ids.remove(tool_call_id);
                        if self.active_foreground_tools.remove(tool_call_id) {
                            if self.active_foreground_tools.is_empty() {
                                self.foreground_tool_pause_started = None;
                            } else {
                                self.foreground_tool_pause_started = Some(Instant::now());
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let progress = match update["sessionUpdate"].as_str() {
            Some("state_update") if root => {
                let previous = self.state;
                self.state.observe(update) && self.state != previous
            }
            Some(
                "agent_message"
                | "agent_message_chunk"
                | "agent_thought"
                | "agent_thought_chunk"
                | "user_message"
                | "user_message_chunk"
                | "session_message"
                | "session_message_chunk"
                | "compaction_summary_chunk",
            ) => update.get("content").is_some_and(has_substantive_content),
            Some(
                "tool_call"
                | "tool_call_update"
                | "tool_call_content_chunk"
                | "plan"
                | "plan_update"
                | "plan_removed"
                | "subagent_update"
                | "compaction_update"
                | "terminal_update"
                | "terminal_output_chunk",
            ) => true,
            Some("notice") => update["title"]
                .as_str()
                .is_some_and(|title| !title.trim().is_empty()),
            _ => false,
        };
        if progress {
            self.record();
        }
        progress
    }

    pub(super) async fn expired(&mut self, authorizing_until: Option<Instant>) {
        loop {
            let mut since = self.last_progress;
            if let Some(until) = authorizing_until {
                since = since.max(until);
            }
            let tool_pause_deadline = self.foreground_tool_pause_deadline();
            let Some(mcp) = &mut self.mcp else {
                let mut deadline = since + self.interval;
                if let Some(pause_deadline) = tool_pause_deadline {
                    deadline = deadline.max(pause_deadline);
                }
                let now = Instant::now();
                let remaining = deadline.saturating_duration_since(now);
                if remaining.is_zero() {
                    return;
                }
                let slice = next_sleep_slice(remaining, self.sleep_slice);
                let slice_start_mono = Instant::now();
                let slice_start_wall = SystemTime::now();
                time::sleep(slice).await;
                if detect_host_sleep_drift(
                    slice,
                    slice_start_mono.elapsed(),
                    SystemTime::now().duration_since(slice_start_wall).ok(),
                    self.host_sleep_tolerance,
                ) {
                    self.record();
                    if self.foreground_tool_pause_started.is_some() {
                        self.foreground_tool_pause_started = Some(Instant::now());
                    }
                    continue;
                }
                if Instant::now() >= deadline {
                    return;
                }
                continue;
            };
            let activity = *mcp.activity.borrow_and_update();
            if let Some(finished_at) = activity.finished_at {
                since = since.max(finished_at);
            }
            let mut deadline = since + self.interval;
            if let Some(pause_deadline) = tool_pause_deadline {
                deadline = deadline.max(pause_deadline);
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if activity.active == 0 && remaining.is_zero() {
                // Synchronize expiration with tool admission on the bridge.
                // An accepted effect cannot race a timeout decision.
                if mcp.revoke_if_idle() {
                    return;
                }
                self.record();
                continue;
            }
            let slice = next_sleep_slice(remaining, self.sleep_slice);
            let slice_start_mono = Instant::now();
            let slice_start_wall = SystemTime::now();
            tokio::select! {
                biased;
                update = mcp.activity.changed() => {
                    if update.is_err() {
                        let final_activity = *mcp.activity.borrow();
                        if let Some(finished_at) = final_activity.finished_at {
                            self.last_progress = self.last_progress.max(finished_at);
                        }
                        self.mcp = None;
                    }
                }
                _ = time::sleep(slice), if activity.active == 0 => {
                    if detect_host_sleep_drift(
                        slice,
                        slice_start_mono.elapsed(),
                        SystemTime::now().duration_since(slice_start_wall).ok(),
                        self.host_sleep_tolerance,
                    ) {
                        self.record();
                        if self.foreground_tool_pause_started.is_some() {
                            self.foreground_tool_pause_started = Some(Instant::now());
                        }
                        continue;
                    }
                    if Instant::now() >= deadline {
                        // Synchronize expiration with tool admission on the bridge.
                        // An accepted effect cannot race a timeout decision.
                        if mcp.revoke_if_idle() {
                            return;
                        }
                        self.record();
                    }
                }
            }
        }
    }

    pub(super) fn error(&self, agent: &str) -> AppError {
        AppError::ExternalAgentPromptInactive {
            agent: agent.to_owned(),
            seconds: self.interval.as_secs(),
        }
    }
}

fn next_sleep_slice(remaining: Duration, max_slice: Duration) -> Duration {
    remaining.min(max_slice)
}

/// Host sleep is not agent silence: on macOS/Windows monotonic timers can jump
/// on wake, while on Linux monotonic clocks pause while wall time jumps.
/// Overrunning a short sleep slice by more than `tolerance` extends the
/// deadline instead of firing a false inactivity timeout.
fn detect_host_sleep_drift(
    expected_slice: Duration,
    monotonic_elapsed: Duration,
    wall_elapsed: Option<Duration>,
    tolerance: Duration,
) -> bool {
    let limit = expected_slice.saturating_add(tolerance);
    monotonic_elapsed > limit || wall_elapsed.is_some_and(|elapsed| elapsed > limit)
}

fn is_daemon_tool(update: &Value) -> bool {
    // Antigravity keeps scheduled wake calls in progress until the wake fires,
    // so they outlive the foreground prompt like daemon commands.
    if matches!(
        update.get("title").and_then(Value::as_str).map(str::trim),
        Some("Run schedule" | "Running schedule")
    ) {
        return true;
    }
    let Some(raw_input) = update.get("rawInput").and_then(Value::as_object) else {
        return false;
    };
    raw_input
        .get("IsDaemon")
        .and_then(Value::as_bool)
        .unwrap_or(false)
        || raw_input
            .get("is_daemon")
            .and_then(Value::as_bool)
            .unwrap_or(false)
}

fn has_substantive_content(content: &Value) -> bool {
    match content {
        Value::Array(items) => items.iter().any(has_substantive_content),
        Value::Object(block) => block.get("type").is_some_and(|kind| {
            kind != "text"
                || block
                    .get("text")
                    .and_then(Value::as_str)
                    .is_some_and(|text| !text.is_empty())
        }),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn substantive_notice_counts_as_prompt_progress() {
        let mut idle = PromptIdle::new(Duration::from_secs(60), None);
        let before = idle.last_progress;
        idle.observe_update(true, &json!({"sessionUpdate": "notice", "title": "   "}));
        assert_eq!(idle.last_progress, before);

        std::thread::sleep(Duration::from_millis(2));
        idle.observe_update(
            true,
            &json!({"sessionUpdate": "notice", "severity": "info", "title": "Retrying upstream request"}),
        );
        assert!(idle.last_progress > before);
    }

    #[test]
    fn sleep_slice_caps_at_sixty_seconds() {
        assert_eq!(
            next_sleep_slice(Duration::from_secs(600), SLEEP_SLICE),
            Duration::from_secs(60)
        );
        assert_eq!(
            next_sleep_slice(Duration::from_secs(25), SLEEP_SLICE),
            Duration::from_secs(25)
        );
    }

    #[test]
    fn host_sleep_drift_detection_respects_ten_second_tolerance() {
        let slice = Duration::from_secs(60);
        // Within 10s tolerance: no drift.
        assert!(!detect_host_sleep_drift(
            slice,
            Duration::from_secs(69),
            Some(Duration::from_secs(70)),
            HOST_SLEEP_TOLERANCE,
        ));
        // Monotonic overrun > 10s (e.g. macOS/Windows wake jump): drift detected.
        assert!(detect_host_sleep_drift(
            slice,
            Duration::from_secs(71),
            Some(Duration::from_secs(60)),
            HOST_SLEEP_TOLERANCE,
        ));
        // Wall-clock overrun > 10s (e.g. Linux suspend where monotonic paused): drift detected.
        assert!(detect_host_sleep_drift(
            slice,
            Duration::from_secs(60),
            Some(Duration::from_secs(95)),
            HOST_SLEEP_TOLERANCE,
        ));
    }

    #[test]
    fn foreground_in_progress_tools_pause_inactivity_until_terminal() {
        let mut idle = PromptIdle::new(Duration::from_secs(60), None);
        assert!(!idle.has_active_foreground_tools());

        // Subagent (non-root) tools do not affect root foreground tool tracking.
        idle.observe_update(
            false,
            &json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "child-1",
                "status": "in_progress"
            }),
        );
        assert!(!idle.has_active_foreground_tools());

        // Root foreground tool enters in_progress.
        idle.observe_update(
            true,
            &json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "root-1",
                "status": "in_progress"
            }),
        );
        assert!(idle.has_active_foreground_tools());

        // Completing a different ID does not clear root-1.
        idle.observe_update(
            true,
            &json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "other",
                "status": "completed"
            }),
        );
        assert!(idle.has_active_foreground_tools());

        // Completing root-1 resumes normal inactivity timing.
        idle.observe_update(
            true,
            &json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "root-1",
                "status": "failed"
            }),
        );
        assert!(!idle.has_active_foreground_tools());
    }

    #[test]
    fn daemon_tools_do_not_pause_inactivity_watchdog() {
        let mut idle = PromptIdle::new(Duration::from_secs(60), None);
        assert!(idle.observe_update(
            true,
            &json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "daemon-1",
                "status": "in_progress",
                "rawInput": {"IsDaemon": true, "CommandLine": "npm run dev"}
            }),
        ));
        assert!(!idle.has_active_foreground_tools());

        // Subsequent updates without rawInput must remain excluded as daemon.
        assert!(idle.observe_update(
            true,
            &json!({
                "sessionUpdate": "tool_call_update",
                "toolCallId": "daemon-1",
                "status": "in_progress"
            }),
        ));
        assert!(!idle.has_active_foreground_tools());

        // Lowercase is_daemon is also excluded.
        assert!(idle.observe_update(
            true,
            &json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "daemon-2",
                "status": "in_progress",
                "rawInput": {"is_daemon": true}
            }),
        ));
        assert!(!idle.has_active_foreground_tools());

        // Antigravity scheduled wake calls outlive the prompt like daemons.
        assert!(idle.observe_update(
            true,
            &json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "schedule-1",
                "title": "Run schedule",
                "status": "in_progress"
            }),
        ));
        assert!(!idle.has_active_foreground_tools());

        assert!(idle.observe_update(
            true,
            &json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "schedule-2",
                "title": "Running schedule",
                "status": "in_progress"
            }),
        ));
        assert!(!idle.has_active_foreground_tools());
    }

    #[tokio::test]
    async fn foreground_tool_pause_caps_at_limit_and_resets_on_status_change() {
        let mut idle = PromptIdle::new(Duration::from_millis(5), None);
        idle.max_foreground_tool_pause = Duration::from_millis(25);

        assert!(idle.observe_update(
            true,
            &json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "stuck-1",
                "status": "in_progress"
            }),
        ));
        assert!(idle.has_active_foreground_tools());
        let first_started = idle.foreground_tool_pause_started.unwrap();

        tokio::time::sleep(Duration::from_millis(5)).await;
        // Another tool status change resets the pause timer.
        assert!(idle.observe_update(
            true,
            &json!({
                "sessionUpdate": "tool_call",
                "toolCallId": "stuck-2",
                "status": "in_progress"
            }),
        ));
        assert!(idle.foreground_tool_pause_started.unwrap() > first_started);

        // Even while stuck-1/stuck-2 remain in_progress, expired() finishes once
        // the bounded pause cap elapses instead of hanging forever.
        tokio::time::timeout(Duration::from_secs(1), idle.expired(None))
            .await
            .expect("watchdog must expire after bounded foreground tool pause");
        assert!(!idle.has_active_foreground_tools());
    }
}
