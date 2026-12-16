//! Lightweight per-turn runaway guard that detects repeated tool calls,
//! unchanged polling, identical results, and same-error-family streaks.
//!
//! Responds in two stages:
//! 1. Soft reminder: injects a concise `<system-reminder>` notice so the model
//!    can change strategy before burning more turns.
//! 2. Hard stop: aborts the execution if the exact same call keeps repeating
//!    past the hard cap.

use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use agena_storage::kernel::{ToolPhase, ToolResult};
use serde_json::Value;

/// Inject a soft reminder on the 3rd identical call (2 already seen).
const EXACT_REPEAT_REMIND_AT: usize = 3;
/// Hard-stop on the 5th identical call (4 already seen), matching legacy behavior.
const EXACT_REPEAT_ABORT_AT: usize = 8;
/// Consecutive rounds with the same error family / unchanged poll / identical result before reminding.
const STREAK_REMIND_AT: usize = 3;
/// Minimum rounds between reminders of the same signal kind.
const REMINDER_COOLDOWN_ROUNDS: usize = 3;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum RunawaySignal {
    ExactActionRepeat,
    SameErrorFamily,
    PollingRepeat,
    ExactResultRepeat,
}

#[derive(Debug, Clone)]
pub(super) struct ToolStepOutcome {
    pub tool_name: String,
    pub failed: bool,
    pub error_family: Option<String>,
    pub result_fingerprint: u64,
}

impl ToolStepOutcome {
    pub(super) fn from_tool_result(tool_name: String, result: &ToolResult) -> Self {
        let failed = result.phase != ToolPhase::Succeeded;
        let error_family = failed.then(|| extract_error_family(&tool_name, &result.value));
        let result_fingerprint = fingerprint_json(&result.value);
        Self {
            tool_name,
            failed,
            error_family,
            result_fingerprint,
        }
    }

    pub(super) fn from_protocol_outcome(
        tool_name: String,
        failed: bool,
        error_code: Option<&str>,
        payload_fingerprint: u64,
    ) -> Self {
        let error_family = failed.then(|| {
            let code = error_code.unwrap_or("protocol_error");
            format!("{tool_name}:{code}")
        });
        Self {
            tool_name,
            failed,
            error_family,
            result_fingerprint: payload_fingerprint,
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct RunawayGuard {
    round: usize,
    last_batch: Option<Vec<String>>,
    exact_repeat_streak: usize,
    pending_exact_repeat_tool: Option<String>,
    error_streak_key: Option<String>,
    error_streak_len: usize,
    polling_streak_fingerprint: Option<u64>,
    polling_streak_len: usize,
    result_streak_key: Option<(String, u64)>,
    result_streak_len: usize,
    last_reminded_round: HashMap<RunawaySignal, usize>,
}

impl RunawayGuard {
    pub(super) fn new() -> Self {
        Self::default()
    }

    /// Checks a batch of tool call signatures before execution.
    /// Returns `Err` when an exact call repeats past the hard abort threshold,
    /// and records signatures so soft reminders can fire after the batch.
    pub(super) fn check_before_batch<'a>(
        &mut self,
        calls: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<(), &'static str> {
        self.pending_exact_repeat_tool = None;
        let batch: Vec<(String, String)> = calls
            .into_iter()
            .map(|(tool, sig)| (tool.to_owned(), sig.to_owned()))
            .collect();
        if batch.is_empty() {
            return Ok(());
        }
        let signatures: Vec<String> = batch.iter().map(|(_, s)| s.clone()).collect();
        let repeated = self.last_batch.as_deref() == Some(signatures.as_slice());
        self.last_batch = Some(signatures);
        self.exact_repeat_streak = if repeated {
            self.exact_repeat_streak.saturating_add(1)
        } else {
            1
        };
        if self.exact_repeat_streak >= EXACT_REPEAT_ABORT_AT {
            return Err("the model repeated the same tool call without progress");
        }
        if self.exact_repeat_streak >= EXACT_REPEAT_REMIND_AT {
            self.pending_exact_repeat_tool = Some(batch[0].0.clone());
        }
        Ok(())
    }

    /// Observes a completed tool batch and optionally returns a concise
    /// `<system-reminder>` message if a runaway pattern crossed its threshold.
    pub(super) fn observe_batch(&mut self, outcomes: &[ToolStepOutcome]) -> Option<String> {
        if outcomes.is_empty() {
            return None;
        }
        self.round += 1;

        let mut triggered: Option<(RunawaySignal, String)> = None;

        // 1. Exact action repeat (flagged in check_before_batch)
        if let Some(tool_name) = self.pending_exact_repeat_tool.take()
            && self.can_remind(RunawaySignal::ExactActionRepeat)
        {
            triggered = Some((
                RunawaySignal::ExactActionRepeat,
                format!(
                    "Repeated identical `{tool_name}` calls detected. Do not call the same arguments again; inspect what changed, try a different approach, or report the blocker."
                ),
            ));
        }

        // 2. Same-error-family streak
        let failed_families: Vec<&str> = outcomes
            .iter()
            .filter_map(|o| o.error_family.as_deref())
            .collect();
        if !failed_families.is_empty() && failed_families.len() == outcomes.len() {
            let first = failed_families[0];
            if failed_families.iter().all(|f| *f == first) {
                if self.error_streak_key.as_deref() == Some(first) {
                    self.error_streak_len += 1;
                } else {
                    self.error_streak_key = Some(first.to_owned());
                    self.error_streak_len = 1;
                }
                if triggered.is_none()
                    && self.error_streak_len >= STREAK_REMIND_AT
                    && self.can_remind(RunawaySignal::SameErrorFamily)
                {
                    triggered = Some((
                        RunawaySignal::SameErrorFamily,
                        format!(
                            "The last {} rounds all failed with `{first}`. Stop retrying the same failing operation; diagnose the root cause, change strategy, or report what is blocked.",
                            self.error_streak_len
                        ),
                    ));
                }
            } else {
                self.error_streak_key = None;
                self.error_streak_len = 0;
            }
        } else {
            self.error_streak_key = None;
            self.error_streak_len = 0;
        }

        // 3. Unchanged polling streak (all calls in round are polling tools with unchanged combined output)
        if outcomes.iter().all(|o| is_polling_tool(&o.tool_name)) {
            let combined = combine_fingerprints(outcomes);
            if self.polling_streak_fingerprint == Some(combined) {
                self.polling_streak_len += 1;
            } else {
                self.polling_streak_fingerprint = Some(combined);
                self.polling_streak_len = 1;
            }
            if triggered.is_none()
                && self.polling_streak_len >= STREAK_REMIND_AT
                && self.can_remind(RunawaySignal::PollingRepeat)
            {
                triggered = Some((
                    RunawaySignal::PollingRepeat,
                    format!(
                        "Polling returned unchanged state {} times in a row. Stop busy-polling; use `shell.wait` / wait for completion notifications, or move on to other work.",
                        self.polling_streak_len
                    ),
                ));
            }
        } else {
            self.polling_streak_fingerprint = None;
            self.polling_streak_len = 0;
        }

        // 4. Single-tool exact result repeat streak (non-polling, non-error)
        if outcomes.len() == 1 && !outcomes[0].failed && !is_polling_tool(&outcomes[0].tool_name) {
            let key = (
                outcomes[0].tool_name.clone(),
                outcomes[0].result_fingerprint,
            );
            if self.result_streak_key.as_ref() == Some(&key) {
                self.result_streak_len += 1;
            } else {
                self.result_streak_key = Some(key);
                self.result_streak_len = 1;
            }
            if triggered.is_none()
                && self.result_streak_len >= STREAK_REMIND_AT
                && self.can_remind(RunawaySignal::ExactResultRepeat)
            {
                triggered = Some((
                    RunawaySignal::ExactResultRepeat,
                    format!(
                        "`{}` returned the exact same output {} times in a row. Avoid redundant calls and advance to the next concrete step.",
                        outcomes[0].tool_name, self.result_streak_len
                    ),
                ));
            }
        } else {
            self.result_streak_key = None;
            self.result_streak_len = 0;
        }

        if let Some((signal, body)) = triggered {
            self.last_reminded_round.insert(signal, self.round);
            return Some(format!("<system-reminder>\n{body}\n</system-reminder>"));
        }
        None
    }

    fn can_remind(&self, signal: RunawaySignal) -> bool {
        self.last_reminded_round
            .get(&signal)
            .is_none_or(|last| self.round.saturating_sub(*last) >= REMINDER_COOLDOWN_ROUNDS)
    }
}

fn is_polling_tool(tool_name: &str) -> bool {
    matches!(
        tool_name,
        "shell.read"
            | "agena.shell.read"
            | "shell.list"
            | "agena.shell.list"
            | "agent.status"
            | "agena.agent.status"
            | "agent.list"
            | "agena.agent.list"
            | "team.status"
            | "agena.team.status"
            | "team.list"
            | "agena.team.list"
            | "cron.list"
            | "agena.cron.list"
    )
}

fn extract_error_family(tool_name: &str, value: &Value) -> String {
    if let Some(code) = value
        .pointer("/failure/code")
        .or_else(|| value.pointer("/error/code"))
        .and_then(Value::as_str)
        && !code.is_empty()
    {
        return format!("{tool_name}:{code}");
    }
    if let Some(msg) = value
        .pointer("/error/message")
        .or_else(|| value.pointer("/failure/user/fallback"))
        .and_then(Value::as_str)
    {
        let first_line = msg.lines().next().unwrap_or("").trim();
        let short: String = first_line.chars().take(64).collect();
        if !short.is_empty() {
            return format!("{tool_name}:{short}");
        }
    }
    format!("{tool_name}:failed")
}

pub(super) fn protocol_fn_label(function: agena_domain::ToolApiFunction) -> &'static str {
    match function {
        agena_domain::ToolApiFunction::List => "tools_list",
        agena_domain::ToolApiFunction::Help => "tools_help",
        agena_domain::ToolApiFunction::Call => "tools_call",
        agena_domain::ToolApiFunction::PluginsList => "plugins_list",
    }
}

pub(super) fn fingerprint_json(value: &Value) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    if let Ok(bytes) = serde_json::to_vec(value) {
        bytes.hash(&mut hasher);
    }
    hasher.finish()
}

fn combine_fingerprints(outcomes: &[ToolStepOutcome]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    for o in outcomes {
        o.tool_name.hash(&mut hasher);
        o.result_fingerprint.hash(&mut hasher);
    }
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn ok_step(tool: &str, payload: Value) -> ToolStepOutcome {
        ToolStepOutcome {
            tool_name: tool.into(),
            failed: false,
            error_family: None,
            result_fingerprint: fingerprint_json(&payload),
        }
    }

    fn err_step(tool: &str, code: &str) -> ToolStepOutcome {
        ToolStepOutcome {
            tool_name: tool.into(),
            failed: true,
            error_family: Some(format!("{tool}:{code}")),
            result_fingerprint: fingerprint_json(&json!({"code": code})),
        }
    }

    #[test]
    fn exact_repeat_reminds_on_third_and_aborts_on_eighth() {
        let mut guard = RunawayGuard::new();

        // Call 1 & 2: clean
        for i in 0..2 {
            assert!(guard.check_before_batch([("fs.read", "sig-a")]).is_ok());
            assert!(
                guard
                    .observe_batch(&[ok_step("fs.read", json!({"n": i}))])
                    .is_none()
            );
        }

        // Call 3: soft reminder
        assert!(guard.check_before_batch([("fs.read", "sig-a")]).is_ok());
        let reminder = guard
            .observe_batch(&[ok_step("fs.read", json!({"n": 2}))])
            .expect("should emit soft reminder on 3rd identical call");
        assert!(reminder.contains("<system-reminder>"));
        assert!(reminder.contains("fs.read"));

        // Call 4: allowed (cooldown suppresses duplicate reminder)
        assert!(guard.check_before_batch([("fs.read", "sig-a")]).is_ok());
        assert!(
            guard
                .observe_batch(&[ok_step("fs.read", json!({"n": 3}))])
                .is_none()
        );

        // Call 8: hard abort after 8 consecutive identical rounds
        guard.exact_repeat_streak = EXACT_REPEAT_ABORT_AT - 1;
        assert!(guard.check_before_batch([("fs.read", "sig-a")]).is_err());
    }

    #[test]
    fn same_error_family_streak_reminds_and_resets_on_success() {
        let mut guard = RunawayGuard::new();
        for _ in 0..2 {
            assert!(
                guard
                    .observe_batch(&[err_step("shell.exec", "tool.failed")])
                    .is_none()
            );
        }
        let reminder = guard
            .observe_batch(&[err_step("shell.exec", "tool.failed")])
            .expect("3rd consecutive same-error-family round should remind");
        assert!(reminder.contains("shell.exec:tool.failed"));

        // Success resets the streak
        assert!(
            guard
                .observe_batch(&[ok_step("shell.exec", json!({"ok": true}))])
                .is_none()
        );
        assert_eq!(guard.error_streak_len, 0);
    }

    #[test]
    fn unchanged_polling_streak_reminds_and_resets_when_output_changes() {
        let mut guard = RunawayGuard::new();
        let unchanged = json!({"state": "running", "output": ""});
        for _ in 0..2 {
            assert!(
                guard
                    .observe_batch(&[ok_step("shell.read", unchanged.clone())])
                    .is_none()
            );
        }
        let reminder = guard
            .observe_batch(&[ok_step("shell.read", unchanged)])
            .expect("3rd unchanged poll should remind");
        assert!(reminder.contains("shell.wait"));

        // New output resets polling streak
        assert!(
            guard
                .observe_batch(&[ok_step("shell.read", json!({"state": "exited"}))])
                .is_none()
        );
        assert_eq!(guard.polling_streak_len, 1);
    }

    #[test]
    fn identical_result_streak_reminds_for_non_polling_tools() {
        let mut guard = RunawayGuard::new();
        let same = json!({"matches": []});
        assert!(
            guard
                .observe_batch(&[ok_step("fs.grep", same.clone())])
                .is_none()
        );
        assert!(
            guard
                .observe_batch(&[ok_step("fs.grep", same.clone())])
                .is_none()
        );
        let reminder = guard
            .observe_batch(&[ok_step("fs.grep", same)])
            .expect("3rd identical result should remind");
        assert!(reminder.contains("fs.grep"));
    }
}
