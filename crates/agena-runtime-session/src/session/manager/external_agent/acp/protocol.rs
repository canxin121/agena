use std::{
    collections::{HashMap, HashSet, VecDeque},
    time::Duration,
};

use agena_domain::ExternalAgent;
use agena_provider::CompletionUsage;
use agena_storage::kernel::{ExternalAgentCursorEntity, ExternalAgentNativeCursor};
use serde_json::{Map, Value, json};
use tokio::time::Instant;

use super::{MAX_CURSOR_BYTES, bounded_string, cursors};

const MAX_PROMPT_CURSORS: usize = 256;
const MAX_PENDING_USER_IDS: usize = 64;
const FOREGROUND_FOLLOWUP_GRACE: Duration = Duration::from_millis(250);

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::session::manager::external_agent) enum Version {
    V1,
    V2,
}

impl Version {
    pub(super) fn initialize_params(
        self,
        agent: &ExternalAgent,
        client_tools: bool,
        terminal_auth: bool,
    ) -> Value {
        let info = json!({"name": "agena", "title": "Agena", "version": env!("CARGO_PKG_VERSION")});
        let elicitation = json!({"form": {}, "url": {}});
        // Antigravity replaces native diffs with whole-file `client_edit_file`
        // when `writeTextFile` is advertised, and does not benefit from client
        // terminal emulation. Keep `readTextFile` while disabling those two.
        let write_text_file = client_tools && !matches!(agent, ExternalAgent::Antigravity);
        let terminal = client_tools && !matches!(agent, ExternalAgent::Antigravity);
        let mut params = match self {
            Self::V1 => json!({
                "protocolVersion": 1,
                "clientCapabilities": {
                    "fs": {"readTextFile": client_tools, "writeTextFile": write_text_file},
                    "terminal": terminal,
                    "elicitation": elicitation,
                    "plan": {},
                    "subagents": {},
                    "session": {"notices": {}, "compaction": {}, "promptSuggestions": {}, "configOptions": {"boolean": {}}, "cursors": {}}
                },
                "clientInfo": info
            }),
            Self::V2 => json!({
                "protocolVersion": 2,
                "capabilities": {
                    "elicitation": elicitation,
                    "session": {"promptSuggestions": {}, "commands": {"skill": {}}}
                },
                "info": info
            }),
        };
        if terminal_auth {
            match self {
                Self::V1 => params["clientCapabilities"]["auth"] = json!({"terminal": true}),
                Self::V2 => params["capabilities"]["auth"] = json!({"terminal": {}}),
            }
        }
        params
    }

    pub(super) fn negotiated(self, response: &Value) -> Option<Self> {
        match response["protocolVersion"].as_u64()? {
            1 => Some(Self::V1),
            2 if self == Self::V2 => Some(Self::V2),
            _ => None,
        }
    }
}

pub(super) fn add_air_capability(params: &mut Value, capability: &str) {
    let air = &mut params["clientCapabilities"]["_meta"]["jetbrains"]["air"];
    air["version"] = json!(1);
    let capabilities = &mut air["capabilities"];
    if let Some(list) = capabilities.as_array_mut() {
        if !list.iter().any(|entry| entry == capability) {
            list.push(json!(capability));
        }
    } else {
        *capabilities = json!([capability]);
    }
}

pub(super) fn advertises_air_capability(response: &Value, capability: &str) -> bool {
    let air = &response["_meta"]["jetbrains"]["air"];
    air["version"].as_u64().is_some_and(|version| version >= 1)
        && air["capabilities"]
            .as_array()
            .is_some_and(|list| list.iter().any(|entry| entry == capability))
}

pub(super) fn normalize_air_subagent_update(update: &mut Value) {
    let state = match update["sessionUpdate"].as_str() {
        Some("subagent_spawned") => json!({"state":"running"}),
        Some("subagent_state_update") => json!({"state":"idle", "stopReason":update["state"]}),
        _ => return,
    };
    let mut normalized = json!({
        "sessionUpdate": "subagent_update",
        "sessionId": update["subagentSessionId"],
        "state": state,
    });
    if update["sessionUpdate"] == "subagent_spawned" {
        normalized["title"] = update["name"].clone();
        normalized["description"] = update["task"].clone();
    }
    *update = normalized;
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum ForegroundState {
    Active,
    #[default]
    Idle,
    Unknown,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum BackgroundState {
    #[default]
    Unreported,
    Empty,
    Active,
    Uncertain,
}

impl BackgroundState {
    fn blocks_completion(self) -> bool {
        matches!(self, Self::Active | Self::Uncertain)
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(in crate::session::manager::external_agent) struct ActivitySnapshot {
    foreground: ForegroundState,
    background: BackgroundState,
}

impl ActivitySnapshot {
    pub(super) fn observe(&mut self, update: &Value) -> bool {
        if update["sessionUpdate"] != "state_update" {
            return false;
        }
        let Some(state) = update["state"].as_str() else {
            return false;
        };
        self.foreground = match state {
            "running" | "requires_action" => ForegroundState::Active,
            "idle" => ForegroundState::Idle,
            _ => ForegroundState::Unknown,
        };
        self.background = match update["background"].as_array() {
            Some(background) if background.is_empty() => BackgroundState::Empty,
            Some(_) => BackgroundState::Active,
            None if self.background.blocks_completion() => BackgroundState::Uncertain,
            None => BackgroundState::Unreported,
        };
        true
    }
}

#[derive(Default)]
struct InheritedForeground {
    inserted_users: HashSet<String>,
    stop: Option<Value>,
}

/// A v2 prompt reply acknowledges insertion. Session state ends the workflow
/// and accounts for work that continues after the foreground becomes idle.
#[derive(Default)]
pub(super) struct PromptLifecycle {
    pub(super) replayed_users: Option<super::ReplayedUsers>,
    message_id: Option<String>,
    observed_user_id: Option<String>,
    cursors: cursors::Book,
    preceding: Option<cursors::Entity>,
    tail: cursors::Tail,
    allow_rewind: bool,
    activity: ActivitySnapshot,
    inherited: Option<InheritedForeground>,
    started: bool,
    observed_side_effects: bool,
    stop: Option<Value>,
    quiet_after: Option<Instant>,
}

impl PromptLifecycle {
    pub(super) fn new(
        activity: ActivitySnapshot,
        preceding: Option<ExternalAgentCursorEntity>,
        allow_rewind: bool,
    ) -> Self {
        let preceding = preceding.and_then(cursors::Entity::restore);
        Self {
            activity,
            inherited: (activity.foreground != ForegroundState::Idle)
                .then(InheritedForeground::default),
            tail: cursors::Tail::new(preceding.clone()),
            preceding,
            allow_rewind,
            ..Self::default()
        }
    }

    pub(super) fn acknowledge(&mut self, message_id: String) {
        if let Some(inherited) = &mut self.inherited
            && inherited.inserted_users.contains(&message_id)
            && let Some(stop) = inherited.stop.take()
        {
            self.stop = Some(stop);
        }
        self.message_id = Some(message_id);
    }

    /// Record the native user message identity for a v1 prompt once the turn
    /// response arrives so `before user_message` cursors and first-turn cursors
    /// can be matched and persisted.
    pub(super) fn acknowledge_v1(&mut self, response_message_id: Option<String>) {
        if self.message_id.is_none() {
            self.message_id = response_message_id.or_else(|| self.observed_user_id.clone());
        }
    }

    /// A steering prompt accepted by a v2 peer starts or extends foreground
    /// work. Clear any previously latched foreground completion so the loop
    /// waits for the steered work instead of settling during a grace window.
    pub(super) fn note_steering_accepted(&mut self, message_id: Option<String>) {
        self.stop = None;
        self.quiet_after = None;
        if self.activity.foreground == ForegroundState::Idle {
            let mut inherited = self.inherited.take().unwrap_or_default();
            if let Some(id) = message_id
                && inherited.inserted_users.len() < MAX_PENDING_USER_IDS
            {
                inherited.inserted_users.insert(id);
            }
            self.inherited = Some(inherited);
            self.started = false;
        }
    }

    pub(super) fn note_side_effect(&mut self) {
        self.observed_side_effects = true;
    }

    pub(super) fn has_side_effects(&self) -> bool {
        self.observed_side_effects
    }

    pub(super) fn observe(&mut self, update: &Value) {
        if update["sessionUpdate"] == "cursor_update" {
            self.cursors
                .observe(update, self.allow_rewind, MAX_PROMPT_CURSORS);
            return;
        }
        if matches!(
            update["sessionUpdate"].as_str(),
            Some(
                "agent_message"
                    | "agent_message_chunk"
                    | "agent_thought"
                    | "agent_thought_chunk"
                    | "tool_call"
                    | "tool_call_update"
                    | "tool_call_content_chunk"
                    | "plan"
                    | "plan_update"
                    | "subagent_update"
                    | "terminal_update"
                    | "terminal_output_chunk"
                    | "compaction_update"
                    | "compaction_summary_chunk"
            )
        ) {
            self.observed_side_effects = true;
        }
        self.tail.observe(update);
        if matches!(
            update["sessionUpdate"].as_str(),
            Some("user_message" | "user_message_chunk")
        ) && let Some(id) = bounded_string(&update["messageId"], MAX_CURSOR_BYTES)
        {
            if self.observed_user_id.is_none() {
                self.observed_user_id = Some(id.clone());
            }
            if let Some(inherited) = &mut self.inherited
                && self.activity.foreground == ForegroundState::Active
                && inherited.inserted_users.len() < MAX_PENDING_USER_IDS
            {
                inherited.inserted_users.insert(id);
            }
        }
        let previous = self.activity.foreground;
        let previous_background = self.activity.background;
        if !self.activity.observe(update) {
            return;
        }
        if previous_background.blocks_completion()
            && self.activity.background == BackgroundState::Empty
        {
            self.quiet_after = Some(Instant::now() + FOREGROUND_FOLLOWUP_GRACE);
        }
        match self.activity.foreground {
            ForegroundState::Active if previous != ForegroundState::Active => {
                if previous == ForegroundState::Idle {
                    self.started = true;
                    self.inherited = None;
                }
                self.stop = None;
                self.quiet_after = None;
            }
            ForegroundState::Idle if previous == ForegroundState::Active => {
                let stop = json!({
                    "stopReason": update["stopReason"],
                    "error": update["error"],
                    "usage": update["usage"],
                });
                if self.started {
                    self.stop = Some(stop);
                } else if let Some(inherited) = &mut self.inherited
                    && update["stopReason"] != "cancelled"
                {
                    // A prompt can join resumed foreground work. Correlate
                    // a late reply with a user message observed in that work.
                    // Leave room for a following foreground interval.
                    self.quiet_after = Some(Instant::now() + FOREGROUND_FOLLOWUP_GRACE);
                    if self.message_id.is_some() {
                        self.stop = Some(stop);
                    } else {
                        inherited.stop = Some(stop);
                    }
                }
                self.started = false;
            }
            ForegroundState::Idle if previous == ForegroundState::Unknown => {
                if self.started {
                    // The new snapshot confirms there is no foreground work.
                    // Its stop reason may predate the loss of observability.
                    self.stop = Some(json!({}));
                }
                self.started = false;
                self.inherited = None;
            }
            _ => {}
        }
    }

    fn completion_ready(&self, steering_pending: bool) -> bool {
        self.message_id.is_some()
            && self.activity.foreground == ForegroundState::Idle
            && !self.activity.background.blocks_completion()
            && !steering_pending
            && self.stop.is_some()
    }

    pub(super) fn completion_deadline(&self, steering_pending: bool) -> Option<Instant> {
        self.quiet_after
            .filter(|_| self.completion_ready(steering_pending))
    }

    pub(super) fn waiting_for_background(&self) -> bool {
        self.message_id.is_some()
            && self.activity.foreground == ForegroundState::Idle
            && self.activity.background == BackgroundState::Active
    }

    pub(super) fn take_result(&mut self, steering_pending: bool) -> Option<Value> {
        if self.completion_ready(steering_pending)
            && self
                .quiet_after
                .is_none_or(|deadline| deadline <= Instant::now())
        {
            self.stop.take()
        } else {
            None
        }
    }

    pub(super) fn into_fork_cursor(self) -> Option<ExternalAgentNativeCursor> {
        self.cursors
            .for_user(self.message_id.as_deref(), self.preceding.as_ref())
    }

    pub(super) fn cursor_tail(&self) -> Option<ExternalAgentCursorEntity> {
        self.tail.latest()
    }
}

pub(super) fn normalize_config_options(value: &mut Value) {
    if let Some(options) = value.get_mut("configOptions").and_then(Value::as_array_mut) {
        for option in options {
            rename(option, "configId", "id");
            if let Some(choices) = option.get_mut("options").and_then(Value::as_array_mut) {
                for choice in choices {
                    rename(choice, "groupId", "group");
                }
            }
        }
    }
}

fn rename(value: &mut Value, from: &str, to: &str) {
    if let Some(object) = value.as_object_mut()
        && let Some(value) = object.remove(from)
    {
        object.insert(to.into(), value);
    }
}

pub(super) fn permission_params(params: &Value) -> Value {
    let mut params = params.clone();
    let mut tool = params["subject"]["toolCall"]
        .as_object()
        .cloned()
        .unwrap_or_default();
    if let Some(title) = params.get("title") {
        tool.insert("title".into(), title.clone());
    }
    params["toolCall"] = Value::Object(tool);
    params
}

pub(super) fn permission_tool_update(params: &Value) -> Option<Value> {
    let subject = &params["subject"];
    if subject["type"] != "tool_call" {
        return None;
    }
    let mut tool = subject["toolCall"].as_object()?.clone();
    tool.insert("sessionUpdate".into(), json!("tool_call_update"));
    Some(Value::Object(tool))
}

#[cfg(test)]
pub(super) fn foreground_usage(value: &Value) -> Option<CompletionUsage> {
    foreground_usage_for_agent(value, false)
}

pub(super) fn foreground_usage_for_agent(
    value: &Value,
    thought_included_in_output: bool,
) -> Option<CompletionUsage> {
    let input_tokens = value["inputTokens"].as_u64()?;
    let raw_output = value["outputTokens"].as_u64()?;
    let raw_thought = value["thoughtTokens"].as_u64().unwrap_or_default();
    let (output_tokens, reasoning_tokens) = if thought_included_in_output {
        let reasoning = raw_thought.min(raw_output);
        (raw_output.saturating_sub(reasoning), reasoning)
    } else {
        (raw_output, raw_thought)
    };
    let mut usage = CompletionUsage {
        input_tokens,
        output_tokens,
        reasoning_tokens,
        cache_read_tokens: value["cachedReadTokens"].as_u64().unwrap_or_default(),
        cache_write_tokens: value["cachedWriteTokens"].as_u64().unwrap_or_default(),
        ..Default::default()
    };
    let total = value["totalTokens"]
        .as_u64()
        .unwrap_or_else(|| input_tokens.saturating_add(raw_output));
    usage.other_tokens = total.saturating_sub(usage.own_total_tokens());
    Some(usage)
}

pub(super) fn parse_antigravity_version(version: &str) -> Option<(u64, u64, u64)> {
    let trimmed = version.trim();
    let rest = trimmed
        .strip_prefix("agy_acp_server_")
        .or_else(|| trimmed.strip_prefix('v'))
        .unwrap_or(trimmed);
    let mut parts = rest.split('.');
    let major: u64 = parts.next()?.parse().ok()?;
    let minor: u64 = parts.next()?.parse().ok()?;
    let patch_raw = parts.next()?;
    let patch_digits: String = patch_raw
        .chars()
        .take_while(|ch| ch.is_ascii_digit())
        .collect();
    if patch_digits.is_empty() {
        return None;
    }
    let patch: u64 = patch_digits.parse().ok()?;
    Some((major, minor, patch))
}

pub(super) fn antigravity_supports_unadvertised_http_mcp(version: Option<&str>) -> bool {
    version
        .and_then(parse_antigravity_version)
        .is_some_and(|parsed| parsed >= (1, 5, 22))
}

pub(super) fn antigravity_steers_with_prompt(version: Option<&str>) -> bool {
    version
        .and_then(parse_antigravity_version)
        .is_some_and(|parsed| parsed >= (1, 5, 0))
}

/// Decision made when a steer prompt is queued on Antigravity `>= 1.5.0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SteerQueueAction {
    /// No assistant output is currently open; record the steer instruction immediately.
    ReleaseNow,
    /// Assistant output is in flight; hold the steer until the next `usage_update`
    /// (or interaction boundary) closes the pre-steer reply segment.
    DeferUntilBoundary,
}

/// Action triggered by an incoming session update or interaction boundary while
/// Antigravity `>= 1.5.0` prompt-based steering is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SteerBoundaryAction {
    None,
    /// Finalize the prior assistant reply segment and release the next deferred steer.
    FinalizePriorAndReleaseSteer,
    /// Finalize the current steered reply segment at a `usage_update` boundary.
    FinalizeReplySegment,
}

/// Tracks Antigravity `>= 1.5.0` `session/prompt` steering boundaries using
/// `usage_update` notifications so consecutive steered replies stay cleanly
/// separated without swallowing the final turn result.
#[derive(Default)]
pub(super) struct AntigravitySteerBoundary {
    pending_steers: usize,
    deferred_steers: usize,
    reply_has_output: bool,
    boundary_crossed: bool,
}

impl AntigravitySteerBoundary {
    pub(super) fn on_steer_queued(&mut self) -> SteerQueueAction {
        self.pending_steers += 1;
        self.boundary_crossed = false;
        if self.reply_has_output {
            self.deferred_steers += 1;
            SteerQueueAction::DeferUntilBoundary
        } else {
            SteerQueueAction::ReleaseNow
        }
    }

    pub(super) fn on_session_update(&mut self, update: &Value) -> SteerBoundaryAction {
        match update["sessionUpdate"].as_str() {
            Some("usage_update") => {
                if self.deferred_steers > 0 {
                    self.deferred_steers -= 1;
                    self.reply_has_output = false;
                    self.boundary_crossed = true;
                    SteerBoundaryAction::FinalizePriorAndReleaseSteer
                } else if self.pending_steers > 0 && self.reply_has_output {
                    self.reply_has_output = false;
                    self.boundary_crossed = true;
                    SteerBoundaryAction::FinalizeReplySegment
                } else {
                    SteerBoundaryAction::None
                }
            }
            Some(
                "agent_message"
                | "agent_message_chunk"
                | "agent_thought"
                | "agent_thought_chunk"
                | "tool_call"
                | "tool_call_update"
                | "plan"
                | "plan_update",
            ) => {
                self.reply_has_output = true;
                SteerBoundaryAction::None
            }
            _ => SteerBoundaryAction::None,
        }
    }

    pub(super) fn on_interaction_boundary(&mut self) -> SteerBoundaryAction {
        if self.deferred_steers > 0 {
            self.deferred_steers -= 1;
            self.reply_has_output = false;
            self.boundary_crossed = true;
            SteerBoundaryAction::FinalizePriorAndReleaseSteer
        } else {
            SteerBoundaryAction::None
        }
    }

    pub(super) fn on_steer_settled(&mut self) {
        self.pending_steers = self.pending_steers.saturating_sub(1);
        if self.pending_steers == 0 {
            self.boundary_crossed = false;
        }
    }

    #[cfg(test)]
    pub(super) fn has_deferred(&self) -> bool {
        self.deferred_steers > 0
    }

    #[cfg(test)]
    pub(super) fn is_active(&self) -> bool {
        self.pending_steers > 0
    }

    #[cfg(test)]
    pub(super) fn boundary_crossed(&self) -> bool {
        self.boundary_crossed
    }
}

/// Flips `completed` to `failed` on execute-class tool updates when the tool
/// reported a non-zero `exitCode` / `exit_code`.
pub(super) fn normalize_tool_exit_code(update: &mut Value) {
    if !matches!(
        update["sessionUpdate"].as_str(),
        Some("tool_call" | "tool_call_update")
    ) {
        return;
    }
    if update["status"].as_str() != Some("completed") {
        return;
    }
    let exit_code = extract_exit_code(update);
    let is_execute = update["kind"].as_str() == Some("execute")
        || update["rawOutput"].get("exitCode").is_some()
        || update["rawOutput"].get("exit_code").is_some();
    if is_execute && exit_code.is_some_and(|code| code != 0) {
        update["status"] = json!("failed");
    }
}

fn extract_exit_code(update: &Value) -> Option<i64> {
    let candidates = [
        &update["rawOutput"]["exitCode"],
        &update["rawOutput"]["exit_code"],
        &update["meta"]["exitCode"],
        &update["meta"]["exit_code"],
        &update["_meta"]["exitCode"],
        &update["_meta"]["exit_code"],
        &update["exitCode"],
        &update["exit_code"],
    ];
    for candidate in candidates {
        if let Some(code) = candidate.as_i64() {
            return Some(code);
        }
    }
    None
}

/// Prepends standard `diff --git` / `---` / `+++` headers to bare `@@ ` hunks
/// in Antigravity `git_patch` diff content blocks.
pub(super) fn normalize_bare_git_patch(update: &mut Value) {
    let Some(content) = update.get_mut("content").and_then(Value::as_array_mut) else {
        return;
    };
    for entry in content {
        let Some(patch) = entry.get("patch") else {
            continue;
        };
        if patch["format"].as_str() != Some("git_patch") {
            continue;
        }
        let Some(text) = patch["text"].as_str() else {
            continue;
        };
        if !text.trim_start().starts_with("@@ ") {
            continue;
        }
        let changes = entry
            .get("changes")
            .or_else(|| patch.get("changes"))
            .and_then(Value::as_array);
        let Some(changes) = changes.filter(|list| list.len() == 1) else {
            continue;
        };
        let Some(path) = changes[0]["path"]
            .as_str()
            .filter(|value| !value.is_empty())
        else {
            continue;
        };
        let old_path = changes[0]["oldPath"]
            .as_str()
            .filter(|value| !value.is_empty())
            .unwrap_or(path);
        let operation = changes[0]["operation"].as_str().unwrap_or("modify");
        let before = if operation == "add" {
            "/dev/null".to_owned()
        } else {
            format!("\"a/{old_path}\"")
        };
        let after = if operation == "delete" {
            "/dev/null".to_owned()
        } else {
            format!("\"b/{path}\"")
        };
        let prefixed =
            format!("diff --git \"a/{old_path}\" \"b/{path}\"\n--- {before}\n+++ {after}\n{text}");
        entry["patch"]["text"] = Value::String(prefixed);
    }
}

/// Converts Antigravity `Run update_steps` tool updates into ACP `plan`
/// updates and drops follow-up status-only updates for those tool calls.
#[derive(Default)]
pub(super) struct AntigravityUpdateStepsTracker {
    tracked: HashSet<(String, String)>,
}

impl AntigravityUpdateStepsTracker {
    /// Returns `true` if the update should be forwarded (possibly rewritten to
    /// `plan`), or `false` if it should be dropped.
    pub(super) fn transform(&mut self, session_id: &str, update: &mut Value) -> bool {
        if !matches!(
            update["sessionUpdate"].as_str(),
            Some("tool_call" | "tool_call_update")
        ) {
            return true;
        }
        let Some(tool_call_id) = update["toolCallId"]
            .as_str()
            .filter(|id| !id.is_empty())
            .map(str::to_owned)
        else {
            return true;
        };
        let key = (session_id.to_owned(), tool_call_id);
        let is_update_steps_title = update["title"].as_str() == Some("Run update_steps")
            && matches!(update["kind"].as_str(), None | Some("other"));
        if !is_update_steps_title && !self.tracked.contains(&key) {
            return true;
        }
        let is_terminal = matches!(
            update["status"].as_str(),
            Some("completed" | "failed" | "cancelled")
        );
        if is_terminal {
            self.tracked.remove(&key);
        } else {
            self.tracked.insert(key);
        }
        let Some(steps) = update["rawInput"]["steps"]
            .as_array()
            .filter(|steps| !steps.is_empty())
        else {
            return false;
        };
        let entries: Vec<Value> = steps
            .iter()
            .filter_map(|step| {
                let content = step["title"]
                    .as_str()
                    .or_else(|| step["content"].as_str())
                    .map(str::trim)
                    .filter(|text| !text.is_empty())?;
                let status = match step["status"].as_str().unwrap_or("pending") {
                    "done" => "completed",
                    other => other,
                };
                let priority = step["priority"].as_str().unwrap_or("medium");
                Some(json!({
                    "content": content,
                    "priority": priority,
                    "status": status,
                }))
            })
            .collect();
        if entries.is_empty() {
            return false;
        }
        *update = json!({
            "sessionUpdate": "plan",
            "entries": entries,
        });
        true
    }
}

const MAX_OPEN_CLIENT_READS: usize = 128;

#[derive(Debug, Clone, PartialEq, Eq)]
struct OpenClientRead {
    session_id: String,
    tool_call_id: String,
    path: String,
}

/// Repairs Antigravity `client_view_file` tool updates that remain `pending`,
/// `in_progress`, or falsely report `failed` even though Agena's
/// `fs/read_text_file` handler already served the file cleanly.
///
/// Also tracks open `client_view_file` calls by `(session_id, tool_call_id)`
/// in FIFO order so `fs/read_text_file` completion can proactively emit a
/// synthetic `completed` `tool_call_update` when Antigravity never closes the
/// tool call on its own.
#[derive(Default)]
pub(super) struct AntigravityReadRepair {
    open_reads: VecDeque<OpenClientRead>,
    early_outcomes: HashMap<String, VecDeque<bool>>,
    served_paths: HashMap<String, bool>,
}

impl AntigravityReadRepair {
    pub(super) fn reset(&mut self) {
        self.open_reads.clear();
        self.early_outcomes.clear();
        self.served_paths.clear();
    }

    /// Records the outcome of a `fs/read_text_file` request.
    ///
    /// If an open `client_view_file` tool call for `path` is already tracked,
    /// pops the oldest matching `(session_id, tool_call_id)` and returns it
    /// when `served == true` so the caller can synthesize a `completed` update.
    pub(super) fn record_attempt(&mut self, path: &str, served: bool) -> Option<(String, String)> {
        let trimmed = path.trim();
        if trimmed.is_empty() {
            return None;
        }
        self.served_paths.insert(trimmed.to_owned(), served);
        if let Some(pos) = self
            .open_reads
            .iter()
            .position(|entry| entry.path == trimmed)
        {
            let entry = self.open_reads.remove(pos)?;
            return served.then_some((entry.session_id, entry.tool_call_id));
        }
        let queue = self.early_outcomes.entry(trimmed.to_owned()).or_default();
        if queue.len() < MAX_OPEN_CLIENT_READS {
            queue.push_back(served);
        }
        None
    }

    pub(super) fn repair_update(&mut self, session_id: &str, update: &mut Value) {
        if !matches!(
            update["sessionUpdate"].as_str(),
            Some("tool_call" | "tool_call_update")
        ) {
            return;
        }
        let Some(title) = update["title"].as_str() else {
            return;
        };
        if title != "Running client_view_file"
            && title != "Run client_view_file?"
            && !title.starts_with("Run client_view_file")
        {
            return;
        }
        let tool_call_id = update["toolCallId"]
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        let status = update["status"].as_str().unwrap_or_default();
        if matches!(status, "completed" | "cancelled") {
            if let Some(id) = tool_call_id.as_deref() {
                self.remove_open(session_id, id);
            }
            return;
        }
        let path = update["locations"]
            .as_array()
            .and_then(|list| list.first())
            .and_then(|loc| loc["path"].as_str())
            .or_else(|| update["rawInput"]["absolute_path"].as_str())
            .or_else(|| update["rawInput"]["path"].as_str());
        let Some(path) = path.map(str::trim).filter(|p| !p.is_empty()) else {
            return;
        };
        let early_served = self
            .early_outcomes
            .get_mut(path)
            .and_then(VecDeque::pop_front);
        let served = early_served.unwrap_or_else(|| self.served_paths.get(path) == Some(&true));
        if served && matches!(status, "pending" | "in_progress" | "failed" | "") {
            let was_failed = status == "failed";
            update["status"] = json!("completed");
            if was_failed && let Some(object) = update.as_object_mut() {
                object.remove("rawOutput");
            }
            if let Some(id) = tool_call_id.as_deref() {
                self.remove_open(session_id, id);
            }
            return;
        }
        if matches!(status, "pending" | "in_progress" | "")
            && let Some(id) = tool_call_id
        {
            let already_tracked = self
                .open_reads
                .iter()
                .any(|entry| entry.session_id == session_id && entry.tool_call_id == id);
            if !already_tracked && self.open_reads.len() < MAX_OPEN_CLIENT_READS {
                self.open_reads.push_back(OpenClientRead {
                    session_id: session_id.to_owned(),
                    tool_call_id: id,
                    path: path.to_owned(),
                });
            }
        }
    }

    fn remove_open(&mut self, session_id: &str, tool_call_id: &str) {
        self.open_reads.retain(|entry| {
            !(entry.session_id == session_id && entry.tool_call_id == tool_call_id)
        });
    }
}

pub(super) fn is_antigravity_user_input_request(params: &Value) -> bool {
    params["toolCall"]["toolCallId"]
        .as_str()
        .is_some_and(|id| id.starts_with("interaction_"))
}

/// Converts an Antigravity `session/request_permission` whose `toolCallId`
/// starts with `interaction_` into an ACP form elicitation payload so users
/// see a clean selection prompt instead of a tool permission dialog.
pub(super) fn antigravity_user_input_to_elicitation(params: &Value) -> Option<Value> {
    if !is_antigravity_user_input_request(params) {
        return None;
    }
    let options = params["options"].as_array()?;
    let choices: Vec<Value> = options
        .iter()
        .filter_map(|option| {
            let id = option["optionId"].as_str()?.trim();
            if id.is_empty() {
                return None;
            }
            let title = option["name"]
                .as_str()
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .unwrap_or(id);
            Some(json!({ "const": id, "title": title }))
        })
        .collect();
    if choices.is_empty() {
        return None;
    }
    let message = params["toolCall"]["rawInput"]["prompt"]
        .as_str()
        .or_else(|| params["toolCall"]["rawInput"]["message"].as_str())
        .or_else(|| params["toolCall"]["title"].as_str())
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .unwrap_or("Select an option");
    Some(json!({
        "mode": "form",
        "message": message,
        "requestedSchema": {
            "type": "object",
            "properties": {
                "option": {
                    "type": "string",
                    "title": message,
                    "oneOf": choices,
                }
            },
            "required": ["option"]
        }
    }))
}

pub(super) fn elicitation_reply_to_permission_outcome(reply: &Value) -> Value {
    if reply["action"].as_str() == Some("accept")
        && let Some(option_id) = reply["content"]["option"]
            .as_str()
            .map(str::trim)
            .filter(|id| !id.is_empty())
    {
        return json!({
            "outcome": {
                "outcome": "selected",
                "optionId": option_id,
            }
        });
    }
    json!({
        "outcome": {
            "outcome": "cancelled",
        }
    })
}

/// Surfaces `option["_meta"]["agy.security.warning"]` prominently at the start
/// of permission option labels (so 256-char label truncation cannot hide it)
/// and in `toolCall["rawInput"]`.
pub(super) fn enrich_antigravity_security_warnings(params: &mut Value) {
    let mut warnings = Vec::new();
    if let Some(options) = params.get_mut("options").and_then(Value::as_array_mut) {
        for option in options {
            let meta = &option["_meta"]["agy.security.warning"];
            let warning = meta
                .as_str()
                .or_else(|| meta["message"].as_str())
                .or_else(|| meta["summary"].as_str())
                .or_else(|| meta["title"].as_str())
                .map(str::trim)
                .filter(|text| !text.is_empty())
                .map(str::to_owned);
            let Some(warning) = warning else {
                continue;
            };
            if let Some(name) = option["name"].as_str()
                && !name.contains(&warning)
            {
                option["name"] = json!(format!("[Security warning: {warning}] {name}"));
            }
            if !warnings.contains(&warning) {
                warnings.push(warning);
            }
        }
    }
    if warnings.is_empty() {
        return;
    }
    let raw_input = &mut params["toolCall"]["rawInput"];
    if !raw_input.is_object() {
        *raw_input = json!({});
    }
    if let Some(object) = raw_input.as_object_mut() {
        object.insert("securityWarning".into(), json!(warnings.join("; ")));
    }
}

/// Normalizes Antigravity `ask_question` elicitation forms (`q1`, `q1_other`,
/// ..., `q10`) and encodes replies back to Antigravity's expected 1-based
/// `const` values and companion `qN_other` fields.
#[derive(Default, Debug, Clone)]
pub(super) struct AntigravityAskQuestionForm {
    questions: HashMap<String, AskQuestionField>,
}

#[derive(Debug, Clone)]
struct AskQuestionField {
    known_consts: HashSet<String>,
    label_to_const: HashMap<String, String>,
    other_field: Option<String>,
    other_const: Option<String>,
    is_multi: bool,
}

impl AntigravityAskQuestionForm {
    /// Sorts `qN` / `qN_other` properties numerically, annotates companion
    /// `qN_other` fields with `_meta.customAnswer` for single- and multi-select
    /// folding, and captures 1-based `const` <-> `label` mappings for reply
    /// round-tripping.
    pub(super) fn prepare(params: &mut Value) -> Self {
        sort_antigravity_ask_question_schema(params);
        let Some(properties) = params
            .pointer_mut("/requestedSchema/properties")
            .and_then(Value::as_object_mut)
        else {
            return Self::default();
        };
        let keys: Vec<String> = properties.keys().cloned().collect();
        let key_set: HashSet<&str> = keys.iter().map(String::as_str).collect();

        // Annotate companion `qN_other` fields so Agena's elicitation layer
        // folds them into `qN` for both single-select and multi-select fields.
        let mut companion_pairs: Vec<(String, String)> = Vec::new();
        for key in &keys {
            if let Some((num, "_other")) = parse_question_key(key) {
                let base_key = format!("q{num}");
                if key_set.contains(base_key.as_str()) {
                    companion_pairs.push((base_key, key.clone()));
                }
            }
        }
        for (base_key, other_key) in &companion_pairs {
            if let Some(other_schema) = properties.get_mut(other_key)
                && let Some(obj) = other_schema.as_object_mut()
            {
                let meta = obj.entry("_meta").or_insert_with(|| json!({}));
                if let Some(meta_obj) = meta.as_object_mut() {
                    meta_obj.insert(
                        "customAnswer".into(),
                        json!({
                            "isCustomAnswer": true,
                            "questionId": base_key,
                        }),
                    );
                }
            }
        }

        let companion_map: HashMap<String, String> = companion_pairs.into_iter().collect();
        let mut questions = HashMap::new();
        for key in &keys {
            if !matches!(parse_question_key(key), Some((_, ""))) {
                continue;
            }
            let Some(schema) = properties.get(key) else {
                continue;
            };
            let is_multi = schema["type"].as_str() == Some("array");
            let option_container = if is_multi { &schema["items"] } else { schema };
            let mut known_consts = HashSet::new();
            let mut label_to_const = HashMap::new();
            let mut other_const = None;

            if let Some(one_of) = option_container["oneOf"].as_array() {
                for item in one_of {
                    let Some(c) = item["const"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    else {
                        continue;
                    };
                    known_consts.insert(c.to_owned());
                    if let Some(title) = item["title"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        label_to_const
                            .entry(title.to_owned())
                            .or_insert_with(|| c.to_owned());
                        if title.eq_ignore_ascii_case("other") {
                            other_const = Some(c.to_owned());
                        }
                    }
                }
            } else if let Some(enums) = option_container["enum"].as_array() {
                let enum_names = option_container["enumNames"].as_array();
                for (idx, item) in enums.iter().enumerate() {
                    let Some(c) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    known_consts.insert(c.to_owned());
                    if let Some(title) = enum_names
                        .and_then(|names| names.get(idx))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                    {
                        label_to_const
                            .entry(title.to_owned())
                            .or_insert_with(|| c.to_owned());
                        if title.eq_ignore_ascii_case("other") {
                            other_const = Some(c.to_owned());
                        }
                    }
                }
            }

            let other_field = companion_map.get(key).cloned();
            if !known_consts.is_empty() || other_field.is_some() {
                questions.insert(
                    key.clone(),
                    AskQuestionField {
                        known_consts,
                        label_to_const,
                        other_field,
                        other_const,
                        is_multi,
                    },
                );
            }
        }

        Self { questions }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.questions.is_empty()
    }

    /// Encodes a user's elicitation `accept` reply back into Antigravity's
    /// 1-based `const` values and `qN_other` companion text fields.
    pub(super) fn encode_reply(&self, reply: &mut Value) {
        if self.questions.is_empty() || reply["action"].as_str() != Some("accept") {
            return;
        }
        let Some(content) = reply.get_mut("content").and_then(Value::as_object_mut) else {
            return;
        };
        for (q_key, field) in &self.questions {
            if field.is_multi {
                let Some(selected) = content.get(q_key).and_then(Value::as_array).cloned() else {
                    continue;
                };
                let mut encoded: Vec<Value> = Vec::with_capacity(selected.len());
                let mut custom_texts: Vec<String> = Vec::new();
                for entry in selected {
                    let Some(raw) = entry.as_str().map(str::trim).filter(|s| !s.is_empty()) else {
                        continue;
                    };
                    if field.known_consts.contains(raw) {
                        encoded.push(Value::String(raw.to_owned()));
                    } else if let Some(mapped) = field.label_to_const.get(raw) {
                        encoded.push(Value::String(mapped.clone()));
                    } else if field.other_field.is_some() {
                        custom_texts.push(raw.to_owned());
                    } else {
                        encoded.push(Value::String(raw.to_owned()));
                    }
                }
                if !custom_texts.is_empty()
                    && let Some(other_key) = &field.other_field
                {
                    let existing = content
                        .get(other_key)
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned);
                    let combined = match existing {
                        Some(prev) => format!("{prev}, {}", custom_texts.join(", ")),
                        None => custom_texts.join(", "),
                    };
                    content.insert(other_key.clone(), Value::String(combined));
                    if let Some(other_c) = &field.other_const
                        && !encoded.iter().any(|v| v.as_str() == Some(other_c.as_str()))
                    {
                        encoded.push(Value::String(other_c.clone()));
                    }
                }
                content.insert(q_key.clone(), Value::Array(encoded));
            } else if let Some(raw) = content
                .get(q_key)
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
            {
                if field.known_consts.contains(&raw) {
                    // Already a valid 1-based const.
                } else if let Some(mapped) = field.label_to_const.get(&raw) {
                    content.insert(q_key.clone(), Value::String(mapped.clone()));
                } else if let Some(other_key) = &field.other_field {
                    let has_other = content
                        .get(other_key)
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty());
                    if !has_other {
                        content.insert(other_key.clone(), Value::String(raw));
                    }
                    if let Some(other_c) = &field.other_const {
                        content.insert(q_key.clone(), Value::String(other_c.clone()));
                    } else {
                        content.remove(q_key);
                    }
                }
            }
            if let Some(other_key) = &field.other_field
                && content
                    .get(other_key)
                    .and_then(Value::as_str)
                    .is_some_and(|s| s.trim().is_empty())
            {
                content.remove(other_key);
            }
        }
    }
}

/// Orders Antigravity `ask_question` elicitation fields (`q1, q2, ..., q10`
/// and companion `qN_other` fields) numerically rather than lexicographically.
pub(super) fn sort_antigravity_ask_question_schema(params: &mut Value) {
    let Some(schema) = params
        .get_mut("requestedSchema")
        .and_then(Value::as_object_mut)
    else {
        return;
    };
    let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) else {
        return;
    };
    if properties.len() < 2
        || !properties
            .keys()
            .any(|key| parse_question_key(key).is_some())
    {
        return;
    }
    let mut entries: Vec<(usize, String, Value)> = properties
        .iter()
        .enumerate()
        .map(|(idx, (k, v))| (idx, k.clone(), v.clone()))
        .collect();
    entries.sort_by(|(idx_a, key_a, _), (idx_b, key_b, _)| {
        match (parse_question_key(key_a), parse_question_key(key_b)) {
            (Some((num_a, sub_a)), Some((num_b, sub_b))) => {
                num_a.cmp(&num_b).then_with(|| sub_a.cmp(sub_b))
            }
            (Some(_), None) => std::cmp::Ordering::Less,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (None, None) => idx_a.cmp(idx_b),
        }
    });
    let mut sorted = Map::with_capacity(entries.len());
    for (_, key, value) in entries {
        sorted.insert(key, value);
    }
    *properties = sorted;

    if let Some(required) = schema.get_mut("required").and_then(Value::as_array_mut) {
        let mut req_items: Vec<(usize, Value)> = required.iter().cloned().enumerate().collect();
        req_items.sort_by(|(idx_a, val_a), (idx_b, val_b)| {
            let key_a = val_a.as_str().and_then(parse_question_key);
            let key_b = val_b.as_str().and_then(parse_question_key);
            match (key_a, key_b) {
                (Some((num_a, sub_a)), Some((num_b, sub_b))) => {
                    num_a.cmp(&num_b).then_with(|| sub_a.cmp(sub_b))
                }
                (Some(_), None) => std::cmp::Ordering::Less,
                (None, Some(_)) => std::cmp::Ordering::Greater,
                (None, None) => idx_a.cmp(idx_b),
            }
        });
        *required = req_items.into_iter().map(|(_, val)| val).collect();
    }
}

fn parse_question_key(key: &str) -> Option<(u64, &str)> {
    let rest = key.strip_prefix('q')?;
    let digits_len = rest.bytes().take_while(|b| b.is_ascii_digit()).count();
    if digits_len == 0 {
        return None;
    }
    let number: u64 = rest[..digits_len].parse().ok()?;
    let suffix = &rest[digits_len..];
    if suffix.is_empty() || suffix.starts_with('_') {
        Some((number, suffix))
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prompt_insertion_and_foreground_idle_leave_background_running() {
        let mut turn = PromptLifecycle::default();
        turn.observe(&json!({
            "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn"
        }));
        turn.acknowledge("prompt".into());
        assert!(turn.take_result(false).is_none());
        turn.observe(&json!({"sessionUpdate": "state_update", "state": "running"}));
        turn.observe(&json!({
            "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn",
            "background": [{"type": "tool_call", "toolCallId": "job"}]
        }));
        assert!(turn.waiting_for_background());
        assert!(turn.take_result(false).is_none());
        turn.observe(
            &json!({"sessionUpdate": "state_update", "state": "idle", "background": null}),
        );
        assert!(!turn.waiting_for_background());
        assert!(turn.take_result(false).is_none());
        turn.observe(&json!({"sessionUpdate": "state_update", "state": "idle", "background": []}));
        assert!(turn.completion_deadline(false).is_some());
        assert!(turn.take_result(false).is_none());
        turn.quiet_after = Some(Instant::now());
        assert_eq!(turn.take_result(false).unwrap()["stopReason"], "end_turn");
    }

    #[test]
    fn resumed_work_does_not_settle_a_prompt_held_until_later() {
        let mut snapshot = ActivitySnapshot::default();
        let running = json!({"sessionUpdate": "state_update", "state": "running"});
        snapshot.observe(&running);
        let mut prompt = PromptLifecycle::new(snapshot, None, false);
        prompt.observe(&running);
        prompt.observe(
            &json!({"sessionUpdate": "state_update", "state": "idle", "stopReason": "max_tokens"}),
        );
        prompt.acknowledge("new-user-message".into());
        assert!(prompt.take_result(false).is_none());
        prompt.observe(&running);
        prompt.observe(&json!({"sessionUpdate": "state_update", "state": "idle"}));
        assert!(prompt.take_result(false).unwrap()["stopReason"].is_null());
    }

    #[test]
    fn a_late_acknowledgment_matches_the_user_message_in_resumed_foreground() {
        let mut snapshot = ActivitySnapshot::default();
        snapshot.observe(&json!({"sessionUpdate": "state_update", "state": "running"}));
        let mut prompt = PromptLifecycle::new(snapshot, None, false);
        prompt.observe(&json!({
            "sessionUpdate": "user_message", "messageId": "inserted",
            "content": [{"type": "text", "text": "Join the running work"}],
        }));
        prompt.observe(&json!({
            "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn",
        }));
        prompt.acknowledge("inserted".into());
        assert!(prompt.completion_deadline(false).is_some());
        prompt.quiet_after = Some(Instant::now());
        assert_eq!(prompt.take_result(false).unwrap()["stopReason"], "end_turn");
    }

    #[test]
    fn regained_observability_settles_confirmed_work_without_a_stale_stop_reason() {
        let mut prompt = PromptLifecycle::default();
        prompt.acknowledge("accepted".into());
        prompt.observe(&json!({"sessionUpdate": "state_update", "state": "running"}));
        prompt.observe(&json!({"sessionUpdate": "state_update", "state": "unknown"}));
        assert!(prompt.take_result(false).is_none());
        prompt.observe(&json!({
            "sessionUpdate": "state_update", "state": "idle", "stopReason": "cancelled",
        }));
        assert_eq!(prompt.take_result(false).unwrap(), json!({}));
    }

    #[test]
    fn initially_unknown_work_can_recover_and_finish_an_inserted_prompt() {
        let mut snapshot = ActivitySnapshot::default();
        snapshot.observe(&json!({"sessionUpdate": "state_update", "state": "unknown"}));
        let mut prompt = PromptLifecycle::new(snapshot, None, false);
        prompt.observe(&json!({"sessionUpdate": "state_update", "state": "running"}));
        prompt.acknowledge("accepted".into());
        prompt.observe(&json!({
            "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn",
        }));
        prompt.quiet_after = Some(Instant::now());
        assert_eq!(prompt.take_result(false).unwrap()["stopReason"], "end_turn");
    }

    #[test]
    fn foreground_usage_preserves_reported_token_categories() {
        let usage = foreground_usage(&json!({
            "inputTokens": 13, "outputTokens": 7, "cachedReadTokens": 5, "totalTokens": 26,
        }))
        .unwrap();
        assert_eq!(usage.own_total_tokens(), 26);
        assert_eq!(usage.cache_read_tokens, 5);
        assert_eq!(usage.other_tokens, 1);
        assert!(!usage.recorded_cost_available);
    }

    #[test]
    fn accepts_the_advertised_fork_cursor_for_the_acknowledged_prompt() {
        let update = |message, cursor, position| {
            json!({
                "sessionUpdate": "cursor_update", "cursorId": cursor, "capabilities": {"fork": {}},
                "anchor": {"type": "user_message", "messageId": message, "position": position}
            })
        };
        let mut turn = PromptLifecycle::default();
        turn.observe(&update("other", "unrelated", "before"));
        turn.observe(&update("input", "opaque-cursor", "before"));
        turn.acknowledge("input".into());
        turn.observe(&update("input", "different-anchor", "after"));
        assert_eq!(
            turn.into_fork_cursor(),
            Some(ExternalAgentNativeCursor {
                message_id: "input".into(),
                cursor_id: Some("opaque-cursor".into()),
                fork: true,
                rewind: false,
            })
        );

        let mut command = PromptLifecycle::default();
        command.observe(&update("other", "unrelated", "before"));
        command.acknowledge("command".into());
        assert_eq!(command.into_fork_cursor().unwrap().cursor_id, None);
    }

    #[test]
    fn accepts_a_capability_withdrawal_without_repeating_the_anchor() {
        let mut turn = PromptLifecycle::default();
        turn.acknowledge("input".into());
        turn.observe(&json!({
            "sessionUpdate":"cursor_update", "cursorId":"opaque", "capabilities":{"fork":{}},
            "anchor":{"type":"user_message", "messageId":"input", "position":"before"},
        }));
        turn.observe(&json!({
            "sessionUpdate":"cursor_update", "cursorId":"opaque", "capabilities":null,
        }));
        let position = turn.into_fork_cursor().unwrap();
        assert_eq!(position.cursor_id.as_deref(), Some("opaque"));
        assert!(!position.fork);
    }

    #[test]
    fn v2_steering_acceptance_clears_latched_stop_and_grace_window() {
        let mut turn = PromptLifecycle::default();
        turn.acknowledge("prompt-1".into());
        turn.observe(&json!({"sessionUpdate": "state_update", "state": "running"}));
        turn.observe(&json!({
            "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn",
            "background": [{"type": "tool_call", "toolCallId": "bg-1"}]
        }));
        turn.observe(&json!({"sessionUpdate": "state_update", "state": "idle", "background": []}));
        assert!(turn.completion_deadline(false).is_some());

        turn.note_steering_accepted(Some("steer-1".into()));
        assert!(turn.take_result(false).is_none());
        assert!(turn.completion_deadline(false).is_none());

        turn.observe(&json!({"sessionUpdate": "state_update", "state": "running"}));
        turn.observe(&json!({
            "sessionUpdate": "state_update", "state": "idle", "stopReason": "end_turn",
        }));
        assert_eq!(turn.take_result(false).unwrap()["stopReason"], "end_turn");
    }

    #[test]
    fn v1_acknowledge_records_observed_user_message_cursor() {
        let mut turn = PromptLifecycle::default();
        turn.observe(&json!({
            "sessionUpdate": "user_message",
            "messageId": "v1-user-1",
            "content": [{"type": "text", "text": "Hello"}]
        }));
        turn.observe(&json!({
            "sessionUpdate": "cursor_update",
            "cursorId": "v1-cursor-before",
            "capabilities": {"fork": {}},
            "anchor": {"type": "user_message", "messageId": "v1-user-1", "position": "before"}
        }));
        turn.acknowledge_v1(None);
        assert_eq!(
            turn.into_fork_cursor(),
            Some(ExternalAgentNativeCursor {
                message_id: "v1-user-1".into(),
                cursor_id: Some("v1-cursor-before".into()),
                fork: true,
                rewind: false,
            })
        );
    }

    #[test]
    fn foreground_usage_avoids_thought_double_count_and_falls_back_without_total() {
        // Antigravity: outputTokens already includes thoughtTokens; missing totalTokens falls back to input + output.
        let usage = foreground_usage_for_agent(
            &json!({
                "inputTokens": 100,
                "outputTokens": 50,
                "thoughtTokens": 20,
            }),
            true,
        )
        .unwrap();
        assert_eq!(usage.input_tokens, 100);
        assert_eq!(usage.output_tokens, 30);
        assert_eq!(usage.reasoning_tokens, 20);
        assert_eq!(usage.other_tokens, 0);
        assert_eq!(usage.own_total_tokens(), 150);

        // With explicit totalTokens on Antigravity.
        let usage_with_total = foreground_usage_for_agent(
            &json!({
                "inputTokens": 100,
                "outputTokens": 50,
                "thoughtTokens": 20,
                "totalTokens": 150,
            }),
            true,
        )
        .unwrap();
        assert_eq!(usage_with_total.output_tokens, 30);
        assert_eq!(usage_with_total.reasoning_tokens, 20);
        assert_eq!(usage_with_total.own_total_tokens(), 150);

        // Non-Antigravity: outputTokens excludes thoughtTokens.
        let standard = foreground_usage_for_agent(
            &json!({
                "inputTokens": 100,
                "outputTokens": 50,
                "thoughtTokens": 20,
            }),
            false,
        )
        .unwrap();
        assert_eq!(standard.output_tokens, 50);
        assert_eq!(standard.reasoning_tokens, 20);
        assert_eq!(standard.own_total_tokens(), 170);
    }

    #[test]
    fn antigravity_version_gates_http_mcp_and_prompt_steering() {
        assert_eq!(parse_antigravity_version("1.5.22"), Some((1, 5, 22)));
        assert_eq!(parse_antigravity_version("v1.5.0-beta.1"), Some((1, 5, 0)));
        assert_eq!(
            parse_antigravity_version("agy_acp_server_1.6.0"),
            Some((1, 6, 0))
        );
        assert_eq!(parse_antigravity_version("unknown"), None);

        assert!(!antigravity_supports_unadvertised_http_mcp(Some("1.5.21")));
        assert!(antigravity_supports_unadvertised_http_mcp(Some("1.5.22")));
        assert!(antigravity_supports_unadvertised_http_mcp(Some(
            "agy_acp_server_1.6.0"
        )));
        assert!(!antigravity_supports_unadvertised_http_mcp(None));

        assert!(!antigravity_steers_with_prompt(Some("1.4.9")));
        assert!(antigravity_steers_with_prompt(Some("1.5.0")));
        assert!(antigravity_steers_with_prompt(Some("1.5.22")));
        assert!(!antigravity_steers_with_prompt(None));
    }

    #[test]
    fn antigravity_initialize_disables_write_text_file_and_terminal_capabilities() {
        let agy = Version::V1.initialize_params(&ExternalAgent::Antigravity, true, false);
        assert_eq!(agy["clientCapabilities"]["fs"]["readTextFile"], true);
        assert_eq!(agy["clientCapabilities"]["fs"]["writeTextFile"], false);
        assert_eq!(agy["clientCapabilities"]["terminal"], false);

        let claude = Version::V1.initialize_params(&ExternalAgent::ClaudeCode, true, false);
        assert_eq!(claude["clientCapabilities"]["fs"]["readTextFile"], true);
        assert_eq!(claude["clientCapabilities"]["fs"]["writeTextFile"], true);
        assert_eq!(claude["clientCapabilities"]["terminal"], true);
    }

    #[test]
    fn antigravity_steer_boundary_tracks_usage_update_boundaries() {
        let mut boundary = AntigravitySteerBoundary::default();
        assert_eq!(
            boundary.on_session_update(&json!({"sessionUpdate": "usage_update"})),
            SteerBoundaryAction::None
        );

        // With active assistant output, steer is deferred until usage_update closes the prior reply.
        assert_eq!(
            boundary.on_session_update(&json!({"sessionUpdate": "agent_message_chunk"})),
            SteerBoundaryAction::None
        );
        assert_eq!(
            boundary.on_steer_queued(),
            SteerQueueAction::DeferUntilBoundary
        );
        assert!(boundary.is_active());
        assert!(boundary.has_deferred());

        assert_eq!(
            boundary.on_session_update(&json!({"sessionUpdate": "agent_message_chunk"})),
            SteerBoundaryAction::None
        );
        assert_eq!(
            boundary.on_session_update(&json!({"sessionUpdate": "usage_update"})),
            SteerBoundaryAction::FinalizePriorAndReleaseSteer
        );
        assert!(!boundary.has_deferred());
        assert!(boundary.boundary_crossed());

        // Subsequent steered reply also finalizes cleanly at its usage_update.
        assert_eq!(
            boundary.on_session_update(&json!({"sessionUpdate": "agent_message_chunk"})),
            SteerBoundaryAction::None
        );
        assert_eq!(
            boundary.on_session_update(&json!({"sessionUpdate": "usage_update"})),
            SteerBoundaryAction::FinalizeReplySegment
        );

        boundary.on_steer_settled();
        assert!(!boundary.is_active());
        assert!(!boundary.boundary_crossed());
    }

    #[test]
    fn normalize_tool_exit_code_flips_completed_execute_on_nonzero_exit() {
        let mut failed = json!({
            "sessionUpdate": "tool_call_update",
            "kind": "execute",
            "status": "completed",
            "rawOutput": {"exitCode": 2, "stdout": "boom"}
        });
        normalize_tool_exit_code(&mut failed);
        assert_eq!(failed["status"], "failed");

        let mut ok = json!({
            "sessionUpdate": "tool_call_update",
            "kind": "execute",
            "status": "completed",
            "rawOutput": {"exitCode": 0}
        });
        normalize_tool_exit_code(&mut ok);
        assert_eq!(ok["status"], "completed");
    }

    #[test]
    fn normalize_bare_git_patch_prepends_headers_for_single_file_hunks() {
        let mut modify = json!({
            "sessionUpdate": "tool_call_update",
            "content": [{
                "type": "diff",
                "patch": {
                    "format": "git_patch",
                    "text": "@@ -1,2 +1,2 @@\n-old\n+new\n"
                },
                "changes": [{"path": "src/main.rs", "operation": "modify"}]
            }]
        });
        normalize_bare_git_patch(&mut modify);
        let text = modify["content"][0]["patch"]["text"].as_str().unwrap();
        assert!(text.starts_with(
            "diff --git \"a/src/main.rs\" \"b/src/main.rs\"\n--- \"a/src/main.rs\"\n+++ \"b/src/main.rs\"\n@@ -1,2 +1,2 @@"
        ));

        let mut added = json!({
            "sessionUpdate": "tool_call_update",
            "content": [{
                "type": "diff",
                "patch": {
                    "format": "git_patch",
                    "text": "@@ -0,0 +1,1 @@\n+hello\n"
                },
                "changes": [{"path": "new.txt", "operation": "add"}]
            }]
        });
        normalize_bare_git_patch(&mut added);
        let added_text = added["content"][0]["patch"]["text"].as_str().unwrap();
        assert!(added_text.contains("--- /dev/null\n+++ \"b/new.txt\"\n"));
    }

    #[test]
    fn update_steps_converts_to_plan_and_drops_followup_without_steps() {
        let mut tracker = AntigravityUpdateStepsTracker::default();
        let mut first = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "call-steps-1",
            "title": "Run update_steps",
            "rawInput": {
                "steps": [
                    {"title": "Inspect code", "status": "done"},
                    {"title": "Fix bug", "status": "in_progress"}
                ]
            }
        });
        assert!(tracker.transform("root-1", &mut first));
        assert_eq!(first["sessionUpdate"], "plan");
        assert_eq!(first["entries"][0]["content"], "Inspect code");
        assert_eq!(first["entries"][0]["status"], "completed");
        assert_eq!(first["entries"][0]["priority"], "medium");
        assert_eq!(first["entries"][1]["status"], "in_progress");

        let mut followup = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "call-steps-1",
            "status": "completed"
        });
        assert!(!tracker.transform("root-1", &mut followup));
        assert!(
            tracker.tracked.is_empty(),
            "terminal update_steps entry must be evicted from tracked set"
        );
    }

    #[test]
    fn client_view_file_read_repair_closes_open_reads_and_repairs_stale_updates() {
        let mut repair = AntigravityReadRepair::default();

        // Case 1: tool_call arrives first, then fs/read_text_file completes -> proactive synthetic closure.
        let mut open = json!({
            "sessionUpdate": "tool_call",
            "toolCallId": "read-1",
            "title": "Running client_view_file",
            "status": "in_progress",
            "locations": [{"path": "/repo/src/main.rs"}]
        });
        repair.repair_update("root-1", &mut open);
        assert_eq!(open["status"], "in_progress");
        assert_eq!(
            repair.record_attempt("/repo/src/main.rs", true),
            Some(("root-1".into(), "read-1".into()))
        );

        // Case 2: fs/read_text_file completes before a failed tool_call_update arrives.
        assert_eq!(repair.record_attempt("/repo/src/lib.rs", true), None);
        let mut update = json!({
            "sessionUpdate": "tool_call_update",
            "toolCallId": "read-2",
            "title": "Running client_view_file",
            "status": "failed",
            "locations": [{"path": "/repo/src/lib.rs"}],
            "rawOutput": {"error": "stale failure"}
        });
        repair.repair_update("root-1", &mut update);
        assert_eq!(update["status"], "completed");
        assert!(update.get("rawOutput").is_none());

        repair.reset();
        assert!(repair.open_reads.is_empty());
        assert!(repair.early_outcomes.is_empty());
        assert!(repair.served_paths.is_empty());
    }

    #[test]
    fn antigravity_user_input_and_security_warnings_are_normalized() {
        let req = json!({
            "toolCall": {
                "toolCallId": "interaction_42",
                "title": "Choose deployment target"
            },
            "options": [
                {"optionId": "staging", "name": "Staging"},
                {"optionId": "prod", "name": "Production"}
            ]
        });
        let elicit = antigravity_user_input_to_elicitation(&req).unwrap();
        assert_eq!(elicit["mode"], "form");
        assert_eq!(
            elicit["requestedSchema"]["properties"]["option"]["oneOf"][0]["const"],
            "staging"
        );
        assert_eq!(
            elicitation_reply_to_permission_outcome(&json!({
                "action": "accept",
                "content": {"option": "prod"}
            })),
            json!({"outcome": {"outcome": "selected", "optionId": "prod"}})
        );
        assert_eq!(
            elicitation_reply_to_permission_outcome(&json!({"action": "decline"})),
            json!({"outcome": {"outcome": "cancelled"}})
        );

        let long_name = format!("Allow {}", "x".repeat(300));
        let mut warned = json!({
            "toolCall": {"toolCallId": "tc-1", "title": "Run shell", "rawInput": {"cmd": "rm -rf"}},
            "options": [
                {
                    "optionId": "allow",
                    "name": long_name,
                    "_meta": {"agy.security.warning": {"title": "Destructive filesystem operation"}}
                }
            ]
        });
        enrich_antigravity_security_warnings(&mut warned);
        assert!(
            warned["options"][0]["name"]
                .as_str()
                .unwrap()
                .starts_with("[Security warning: Destructive filesystem operation] ")
        );
        assert_eq!(
            warned["toolCall"]["rawInput"]["securityWarning"],
            "Destructive filesystem operation"
        );
    }

    #[test]
    fn antigravity_ask_question_form_folds_other_and_roundtrips_one_based_consts() {
        let mut params = json!({
            "mode": "form",
            "message": "Questions",
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "q2_other": {"type": "string", "title": "Other"},
                    "q1": {
                        "type": "string",
                        "title": "Framework?",
                        "oneOf": [
                            {"const": "1", "title": "Rust"},
                            {"const": "2", "title": "Go"},
                            {"const": "3", "title": "Other"}
                        ]
                    },
                    "q1_other": {"type": "string", "title": "Other"},
                    "q2": {
                        "type": "array",
                        "title": "Targets?",
                        "items": {
                            "type": "string",
                            "oneOf": [
                                {"const": "1", "title": "Linux"},
                                {"const": "2", "title": "macOS"},
                                {"const": "3", "title": "Other"}
                            ]
                        }
                    }
                },
                "required": ["q2", "q1"]
            }
        });
        let form = AntigravityAskQuestionForm::prepare(&mut params);
        assert!(!form.is_empty());

        // Companion qN_other fields are annotated for folding in Agena's elicitation layer.
        assert_eq!(
            params["requestedSchema"]["properties"]["q1_other"]["_meta"]["customAnswer"],
            json!({"isCustomAnswer": true, "questionId": "q1"})
        );
        assert_eq!(
            params["requestedSchema"]["properties"]["q2_other"]["_meta"]["customAnswer"],
            json!({"isCustomAnswer": true, "questionId": "q2"})
        );

        // Labels and custom answers round-trip to 1-based consts + qN_other.
        let mut reply = json!({
            "action": "accept",
            "content": {
                "q1": "Rust",
                "q1_other": "   ",
                "q2": ["Linux", "FreeBSD"]
            }
        });
        form.encode_reply(&mut reply);
        assert_eq!(reply["content"]["q1"], "1");
        assert!(reply["content"].get("q1_other").is_none());
        assert_eq!(reply["content"]["q2"], json!(["1", "3"]));
        assert_eq!(reply["content"]["q2_other"], "FreeBSD");
    }

    #[test]
    fn sort_antigravity_ask_question_schema_orders_q_keys_numerically() {
        let mut params = json!({
            "requestedSchema": {
                "type": "object",
                "properties": {
                    "q10": {"type": "string"},
                    "q2_other": {"type": "string"},
                    "q1": {"type": "string"},
                    "q2": {"type": "string"},
                    "notes": {"type": "string"}
                },
                "required": ["q10", "q2", "q1"]
            }
        });
        sort_antigravity_ask_question_schema(&mut params);
        let keys: Vec<&str> = params["requestedSchema"]["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys, vec!["q1", "q2", "q2_other", "q10", "notes"]);
        assert_eq!(
            params["requestedSchema"]["required"],
            json!(["q1", "q2", "q10"])
        );
    }
}
