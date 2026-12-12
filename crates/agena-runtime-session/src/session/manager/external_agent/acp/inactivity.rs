use std::time::Duration;

use serde_json::Value;
use tokio::time::{self, Instant};

use super::{AppError, mcp, protocol::ActivitySnapshot};

const DEFAULT_SECONDS: u64 = 180;

pub(super) struct PromptIdle {
    interval: Duration,
    last_progress: Instant,
    state: ActivitySnapshot,
    mcp: Option<mcp::ToolProgress>,
}

impl PromptIdle {
    pub(super) fn after_send(mcp: Option<mcp::ToolProgress>) -> Self {
        let seconds = std::env::var("AGENA_ACP_PROMPT_IDLE_TIMEOUT_SECS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
            .filter(|seconds| (1..=86_400).contains(seconds))
            .unwrap_or(DEFAULT_SECONDS);
        Self::new(Duration::from_secs(seconds), mcp)
    }

    pub(super) fn new(interval: Duration, mcp: Option<mcp::ToolProgress>) -> Self {
        Self {
            interval,
            last_progress: Instant::now(),
            state: ActivitySnapshot::default(),
            mcp,
        }
    }

    pub(super) fn record(&mut self) {
        self.last_progress = Instant::now();
    }

    pub(super) fn observe_update(&mut self, root: bool, update: &Value) {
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
    }

    pub(super) async fn expired(&mut self, authorizing_until: Option<Instant>) {
        loop {
            let mut since = self.last_progress;
            if let Some(until) = authorizing_until {
                since = since.max(until);
            }
            let Some(mcp) = &mut self.mcp else {
                time::sleep_until(since + self.interval).await;
                return;
            };
            let activity = *mcp.activity.borrow_and_update();
            if let Some(finished_at) = activity.finished_at {
                since = since.max(finished_at);
            }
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
                _ = time::sleep_until(since + self.interval), if activity.active == 0 => {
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

    pub(super) fn error(&self, agent: &str) -> AppError {
        AppError::ExternalAgentPromptInactive {
            agent: agent.to_owned(),
            seconds: self.interval.as_secs(),
        }
    }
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
}
