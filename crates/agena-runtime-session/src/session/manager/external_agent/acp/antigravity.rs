use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fs::File,
    io::{Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    time::SystemTime,
};

use chrono::DateTime;
use serde_json::{Map, Value, json};

use super::super::{
    extract_call_mcp_tool_agena_function_from_args, extract_target_tool_from_args,
    is_injected_agena_mcp_tool_name,
};

const MAX_SUBAGENT_DEPTH: usize = 8;
const MAX_JSON_FILE_BYTES: usize = 2 * 1024 * 1024;
const MAX_TRANSCRIPT_READ_BYTES: usize = 4 * 1024 * 1024;
const MAX_TOOL_OUTPUT_CHARS: usize = 32 * 1024;
const MAX_MCP_HINTS_PER_CHILD: usize = 16;
const MAX_INBOX_FILES: usize = 2_048;

const HIGH_PRIORITY_MESSAGE: &str = "MESSAGE_PRIORITY_HIGH";
const LOW_PRIORITY_MESSAGE: &str = "MESSAGE_PRIORITY_LOW";
const STOP_NOTICE_REASONS: &[&str] = &[
    "stopped due to server restart",
    "stopped due to user force cancellation",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::session::manager::external_agent) struct AntigravityMcpHint {
    pub(in crate::session::manager::external_agent) seq: u64,
    pub(in crate::session::manager::external_agent) mcp_function: String,
    pub(in crate::session::manager::external_agent) target_tool: Option<String>,
}

#[derive(Clone, Debug)]
pub(in crate::session::manager::external_agent) struct ActiveAntigravityChild {
    pub(in crate::session::manager::external_agent) native_id: String,
    pub(in crate::session::manager::external_agent) alive: bool,
    pub(in crate::session::manager::external_agent) last_activity_seq: u64,
    pub(in crate::session::manager::external_agent) recent_mcp_hints: Vec<AntigravityMcpHint>,
}

#[derive(Default)]
pub(super) struct PollOutcome {
    pub(super) updates: Vec<(String, Value)>,
    pub(super) disk_progress: bool,
    pub(super) has_alive_subagents: bool,
    pub(super) active_children: Vec<ActiveAntigravityChild>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct FileFingerprint {
    len: u64,
    modified: Option<SystemTime>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ChildLifecycleState {
    state: String,
    stop_reason: Option<String>,
    error_message: Option<String>,
}

impl ChildLifecycleState {
    fn running() -> Self {
        Self {
            state: "running".to_owned(),
            stop_reason: None,
            error_message: None,
        }
    }

    fn completed() -> Self {
        Self {
            state: "completed".to_owned(),
            stop_reason: Some("end_turn".to_owned()),
            error_message: None,
        }
    }

    fn cancelled() -> Self {
        Self {
            state: "cancelled".to_owned(),
            stop_reason: Some("cancelled".to_owned()),
            error_message: None,
        }
    }

    fn failed(message: Option<String>) -> Self {
        Self {
            state: "failed".to_owned(),
            stop_reason: Some("error".to_owned()),
            error_message: message.filter(|m| !m.trim().is_empty()),
        }
    }

    fn to_acp_value(&self) -> Value {
        let mut obj = json!({ "state": self.state });
        if let Some(reason) = &self.stop_reason {
            obj["stopReason"] = json!(reason);
        }
        if let Some(message) = &self.error_message {
            obj["error"] = json!({ "message": message });
        }
        obj
    }
}

struct PendingChildTool {
    call_id: String,
    tool_name: String,
    is_agena_mcp: bool,
}

#[derive(Clone, Debug)]
struct InboxMessage {
    id: Option<String>,
    stem: String,
    sender: String,
    recipient: Option<String>,
    timestamp_ms: Option<i64>,
    priority: Option<String>,
    content: Option<String>,
    source_conversation_id: Option<String>,
    tool_conversation_id: Option<String>,
    tool_call_id: Option<String>,
    tool_call_name: Option<String>,
}

#[derive(Default)]
struct ParentInboxSummary {
    reported: HashMap<String, ParentChildReport>,
    stopped_at_ms: Option<i64>,
}

#[derive(Clone, Debug)]
struct ParentChildReport {
    latest_ts_ms: i64,
    read: bool,
}

#[derive(Clone, Debug)]
struct DiskSwarmMember {
    name: String,
    killed: bool,
    parked: bool,
    stopped: bool,
    working: bool,
}

struct TrackedChild {
    parent_id: String,
    title: String,
    description: Option<String>,
    lifecycle: ChildLifecycleState,
    alive: bool,
    settled_snapshot: Option<(Option<FileFingerprint>, usize)>,
    parent_tool_call_id: Option<String>,
    linked_parent_tool: bool,
    initial_prompt: Option<String>,
    sent_initial_prompt: bool,
    transcript_offset: u64,
    transcript_fingerprint: Option<FileFingerprint>,
    last_step_timestamp_ms: Option<i64>,
    last_error_message: Option<String>,
    pending_tools: VecDeque<PendingChildTool>,
    live_background_tasks: HashMap<String, String>,
    next_tool_seq: u64,
    next_message_seq: u64,
    next_mcp_hint_seq: u64,
    last_activity_seq: u64,
    recent_mcp_hints: VecDeque<AntigravityMcpHint>,
}

/// Bridges Antigravity CLI (`agy`) on-disk subagent state under
/// `<app_data_dir>/brain/<session_id>/.system_generated/` into standard ACP
/// `session/update` events (`subagent_update`, `tool_call_content_chunk`,
/// child `session_message`, `user_message`, `agent_thought`, `agent_message`,
/// `tool_call`, `tool_call_update`, and `notice`).
pub(super) struct AntigravitySubagentBridge {
    brain_root: PathBuf,
    root_session_id: String,
    already_mirrored: HashSet<String>,
    root_transcript_fingerprint: Option<FileFingerprint>,
    root_initialized: bool,
    activity_seq: u64,
    children: BTreeMap<String, TrackedChild>,
}

impl AntigravitySubagentBridge {
    pub(super) fn new(
        app_data_dir: PathBuf,
        root_session_id: String,
        already_mirrored: HashSet<String>,
    ) -> Self {
        Self {
            brain_root: app_data_dir.join("brain"),
            root_session_id,
            already_mirrored,
            root_transcript_fingerprint: None,
            root_initialized: false,
            activity_seq: 0,
            children: BTreeMap::new(),
        }
    }

    /// Seeds pre-existing terminal (`!alive`) subagents on disk as baseline
    /// snapshots without replaying their historical transcripts.
    ///
    /// When a user switches a native Antigravity session (which may already
    /// have dozens of historical completed subagents) into Agena, seeding
    /// prevents the first poll from replaying thousands of old transcript
    /// lines synchronously inside the ACP loop. Pre-existing `alive`
    /// subagents, newly spawned subagents, and later revivals of seeded
    /// subagents are still mirrored normally on subsequent `poll()` calls.
    pub(super) fn seed_existing_terminal_children(&mut self) {
        if !self.root_initialized {
            self.root_transcript_fingerprint = self
                .safe_transcript_path(&self.root_session_id)
                .and_then(|path| file_fingerprint(&path));
            self.root_initialized = true;
        }
        let mut outcome = PollOutcome::default();
        let mut visited = HashSet::new();
        visited.insert(self.root_session_id.clone());
        let root = self.root_session_id.clone();
        self.scan_parent(&root, 0, true, &mut visited, &mut outcome);
    }

    pub(super) fn poll(&mut self) -> PollOutcome {
        let mut outcome = PollOutcome::default();

        // Check root transcript progress so long thinking / built-in tool steps
        // keep the prompt inactivity timer alive.
        let next_root_fp = self
            .safe_transcript_path(&self.root_session_id)
            .and_then(|path| file_fingerprint(&path));
        if self.root_initialized {
            if next_root_fp.is_some() && next_root_fp != self.root_transcript_fingerprint {
                outcome.disk_progress = true;
            }
        } else {
            self.root_initialized = true;
        }
        self.root_transcript_fingerprint = next_root_fp;

        let mut visited = HashSet::new();
        visited.insert(self.root_session_id.clone());
        let root = self.root_session_id.clone();
        self.scan_parent(&root, 0, false, &mut visited, &mut outcome);

        outcome.has_alive_subagents = self.children.values().any(|child| child.alive);
        outcome.active_children = self
            .children
            .iter()
            .map(|(id, child)| ActiveAntigravityChild {
                native_id: id.clone(),
                alive: child.alive,
                last_activity_seq: child.last_activity_seq,
                recent_mcp_hints: child.recent_mcp_hints.iter().cloned().collect(),
            })
            .collect();
        outcome
    }

    fn scan_parent(
        &mut self,
        parent_id: &str,
        depth: usize,
        seed_terminal_only: bool,
        visited: &mut HashSet<String>,
        outcome: &mut PollOutcome,
    ) {
        if depth >= MAX_SUBAGENT_DEPTH || !is_safe_session_id(parent_id) {
            return;
        }

        let parent_inbox = self.read_parent_inbox_summary(parent_id);
        let swarm_members = self.read_swarm_members(parent_id);

        let mut candidates: BTreeMap<String, Option<Value>> = BTreeMap::new();
        if let Some(subagents_dir) = safe_path_under(
            &self.brain_root,
            &[parent_id, ".system_generated", "subagents"],
            true,
        ) && let Ok(entries) = std::fs::read_dir(&subagents_dir)
        {
            let mut paths: Vec<PathBuf> = entries
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.extension().and_then(|ext| ext.to_str()) == Some("json"))
                .collect();
            paths.sort();

            for path in paths {
                let Some(doc) = read_json_file(&path) else {
                    continue;
                };
                let fallback_id = path
                    .file_stem()
                    .and_then(|stem| stem.to_str())
                    .unwrap_or_default();
                let child_id = doc["conversationId"]
                    .as_str()
                    .map(str::trim)
                    .filter(|id| !id.is_empty())
                    .unwrap_or(fallback_id)
                    .to_owned();
                if is_safe_session_id(&child_id) {
                    candidates.insert(child_id, Some(doc));
                }
            }
        }

        for conv_id in swarm_members.keys() {
            candidates.entry(conv_id.clone()).or_insert(None);
        }

        let mut discovered_children = Vec::new();
        for (child_id, doc) in candidates {
            if !visited.insert(child_id.clone()) {
                continue;
            }
            let swarm_member = swarm_members.get(&child_id);
            let title = extract_child_title(doc.as_ref(), swarm_member, &child_id);
            let raw_state = doc.as_ref().and_then(|d| d["state"].as_str());
            self.sync_child(
                parent_id,
                &child_id,
                title,
                raw_state,
                swarm_member,
                &parent_inbox,
                seed_terminal_only,
                outcome,
            );
            discovered_children.push(child_id);
        }

        for child_id in discovered_children {
            self.scan_parent(&child_id, depth + 1, seed_terminal_only, visited, outcome);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn sync_child(
        &mut self,
        parent_id: &str,
        child_id: &str,
        title: String,
        raw_state: Option<&str>,
        swarm_member: Option<&DiskSwarmMember>,
        parent_inbox: &ParentInboxSummary,
        seed_terminal_only: bool,
        outcome: &mut PollOutcome,
    ) {
        let (child_messages, child_read_receipts) = self.read_inbox_with_receipts(child_id);
        let child_inbox_count = child_messages.len();
        let transcript_path = self.safe_transcript_path(child_id);
        let next_fp = transcript_path.as_deref().and_then(file_fingerprint);

        // Compute true lifecycle state before deciding whether to skip historical replay.
        let (mut lifecycle, mut alive) = self.resolve_child_lifecycle(
            parent_id,
            child_id,
            raw_state,
            swarm_member,
            parent_inbox,
            &child_messages,
            &child_read_receipts,
            transcript_path.as_deref(),
            next_fp,
        );

        let is_new = !self.children.contains_key(child_id);
        if seed_terminal_only && (alive || !is_new) {
            return;
        }
        let skip_historical_replay =
            is_new && !alive && (seed_terminal_only || self.already_mirrored.contains(child_id));
        if is_new {
            self.activity_seq += 1;
            let seq = self.activity_seq;
            let initial_fp = skip_historical_replay.then_some(next_fp).flatten();
            let initial_offset = initial_fp.map_or(0, |fp| fp.len);
            self.children.insert(
                child_id.to_owned(),
                TrackedChild {
                    parent_id: parent_id.to_owned(),
                    title: title.clone(),
                    description: None,
                    lifecycle: lifecycle.clone(),
                    alive,
                    settled_snapshot: None,
                    parent_tool_call_id: None,
                    linked_parent_tool: skip_historical_replay,
                    initial_prompt: None,
                    sent_initial_prompt: skip_historical_replay,
                    transcript_offset: initial_offset,
                    transcript_fingerprint: initial_fp,
                    last_step_timestamp_ms: None,
                    last_error_message: None,
                    pending_tools: VecDeque::new(),
                    live_background_tasks: HashMap::new(),
                    next_tool_seq: 0,
                    next_message_seq: 0,
                    next_mcp_hint_seq: 0,
                    last_activity_seq: seq,
                    recent_mcp_hints: VecDeque::new(),
                },
            );
            if !skip_historical_replay {
                outcome.disk_progress = true;
            }
        }

        // Discover initial prompt and parent invoke_subagent/swarm toolCallId from
        // the child's inbox if we haven't found both yet.
        let needs_inbox = self.children.get(child_id).is_some_and(|child| {
            child.initial_prompt.is_none() || child.parent_tool_call_id.is_none()
        });
        if needs_inbox {
            let (prompt, parent_tool_call_id) =
                extract_launch_from_messages(&child_messages, parent_id, child_id);
            if let Some(child) = self.children.get_mut(child_id) {
                if child.initial_prompt.is_none()
                    && let Some(prompt) = prompt
                {
                    child.description = Some(summarize_prompt(&prompt));
                    child.initial_prompt = Some(prompt);
                }
                if child.parent_tool_call_id.is_none() && parent_tool_call_id.is_some() {
                    child.parent_tool_call_id = parent_tool_call_id;
                }
            }
        }

        // Tail newly appended lines from the child's transcript.jsonl FIRST so
        // terminal subagent_update always arrives after final messages/tool results.
        let mut tailed = Vec::new();
        let mut progressed = false;
        if let Some(child) = self.children.get_mut(child_id)
            && !skip_historical_replay
            && let Some(path) = transcript_path.as_deref()
            && next_fp.is_some()
            && next_fp != child.transcript_fingerprint
        {
            let (new_offset, lines) = read_new_jsonl_lines(path, child.transcript_offset);
            if new_offset != child.transcript_offset || !lines.is_empty() {
                child.transcript_offset = new_offset;
                progressed = true;
            }
            child.transcript_fingerprint = next_fp;
            for line in lines {
                parse_child_transcript_line(child_id, child, &line, &mut tailed);
            }
            if progressed {
                self.activity_seq += 1;
                child.last_activity_seq = self.activity_seq;
                outcome.disk_progress = true;
            }
        }

        // Re-evaluate lifecycle if transcript tail revealed a live background task
        // or a fatal ERROR_MESSAGE error.
        if let Some(child) = self.children.get(child_id) {
            if !alive
                && lifecycle.state == "completed"
                && let Some(err) = child.last_error_message.clone()
                && parent_inbox.stopped_at_ms.is_none()
            {
                lifecycle = ChildLifecycleState::failed(Some(err));
            }
            if !alive
                && !child.live_background_tasks.is_empty()
                && !is_explicit_terminal_disk_state(raw_state, swarm_member)
                && parent_inbox.stopped_at_ms.is_none()
            {
                lifecycle = ChildLifecycleState::running();
                alive = true;
            }
        }

        let mut emit_subagent_update = is_new && !skip_historical_replay;
        let mut link_update = None;
        let mut prompt_update = None;
        let mut subagent_payload = None;
        let mut initial_registration_payload = None;

        if let Some(child) = self.children.get_mut(child_id) {
            if child.parent_id != parent_id {
                child.parent_id = parent_id.to_owned();
                emit_subagent_update = true;
            }
            if child.title != title {
                child.title = title;
                emit_subagent_update = true;
            }
            if !child.alive && alive {
                child.last_error_message = None;
            }
            if child.lifecycle != lifecycle || child.alive != alive {
                child.lifecycle = lifecycle.clone();
                child.alive = alive;
                if alive {
                    child.settled_snapshot = None;
                }
                emit_subagent_update = true;
                self.activity_seq += 1;
                child.last_activity_seq = self.activity_seq;
                outcome.disk_progress = true;
            } else if child.settled_snapshot.is_some()
                && child.settled_snapshot != Some((next_fp, child_inbox_count))
                && alive
            {
                child.settled_snapshot = None;
            }

            if !child.linked_parent_tool
                && let Some(tool_call_id) = child.parent_tool_call_id.clone()
            {
                child.linked_parent_tool = true;
                link_update = Some((
                    child.parent_id.clone(),
                    json!({
                        "sessionUpdate": "tool_call_content_chunk",
                        "toolCallId": tool_call_id,
                        "content": {
                            "type": "session",
                            "sessionId": child_id,
                        },
                    }),
                ));
            }

            if !child.sent_initial_prompt
                && let Some(prompt) = child.initial_prompt.clone()
            {
                child.sent_initial_prompt = true;
                prompt_update = Some((
                    child_id.to_owned(),
                    json!({
                        "sessionUpdate": "session_message",
                        "messageId": format!("init:{child_id}"),
                        "content": [{
                            "type": "text",
                            "text": prompt,
                        }],
                    }),
                ));
            }

            if emit_subagent_update {
                let build_payload = |state_obj: &ChildLifecycleState| {
                    let mut payload = json!({
                        "sessionUpdate": "subagent_update",
                        "sessionId": child_id,
                        "title": child.title,
                        "state": state_obj.to_acp_value(),
                    });
                    if let Some(description) = &child.description {
                        payload["description"] = json!(description);
                    }
                    (child.parent_id.clone(), payload)
                };

                if is_new && !alive && (prompt_update.is_some() || !tailed.is_empty()) {
                    // Register the child first so state.accepts_session accepts its
                    // prompt/transcript updates, then emit the terminal subagent_update last.
                    initial_registration_payload =
                        Some(build_payload(&ChildLifecycleState::running()));
                }
                subagent_payload = Some(build_payload(&child.lifecycle));
            }
        }

        // Ordering guarantee:
        // - Running subagent_update (or initial registration for a brand-new already-terminal
        //   child that has transcript lines to emit) goes BEFORE link/prompt/transcript updates
        //   so `accepts_session` is established.
        // - Terminal subagent_update goes AFTER all prompt/transcript updates so the child
        //   mirror finishes cleanly without spawning an extra spurious execution/round.
        if alive {
            if let Some(update) = subagent_payload {
                outcome.updates.push(update);
            }
            if let Some(update) = link_update {
                outcome.updates.push(update);
            }
            if let Some(update) = prompt_update {
                outcome.updates.push(update);
            }
            outcome.updates.extend(tailed);
        } else {
            if let Some(update) = initial_registration_payload {
                outcome.updates.push(update);
            }
            if let Some(update) = link_update {
                outcome.updates.push(update);
            }
            if let Some(update) = prompt_update {
                outcome.updates.push(update);
            }
            outcome.updates.extend(tailed);
            if let Some(update) = subagent_payload {
                outcome.updates.push(update);
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn resolve_child_lifecycle(
        &self,
        parent_id: &str,
        child_id: &str,
        raw_state: Option<&str>,
        swarm_member: Option<&DiskSwarmMember>,
        parent_inbox: &ParentInboxSummary,
        child_messages: &[InboxMessage],
        child_read_receipts: &HashMap<String, bool>,
        transcript_path: Option<&Path>,
        next_fp: Option<FileFingerprint>,
    ) -> (ChildLifecycleState, bool) {
        // 1. Explicit terminal disk state in subagents/<id>.json takes precedence.
        if let Some(explicit) = map_explicit_terminal_state(raw_state) {
            return (explicit, false);
        }

        // 2. Swarm roster state in .system_generated/swarm/members.json.
        if let Some(member) = swarm_member {
            if member.killed {
                return (ChildLifecycleState::completed(), false);
            }
            if member.stopped {
                return (ChildLifecycleState::cancelled(), false);
            }
            if member.parked {
                return (ChildLifecycleState::completed(), false);
            }
            if member.working {
                if self.is_stopped_by_notice(
                    child_id,
                    child_messages,
                    child_read_receipts,
                    parent_inbox.stopped_at_ms,
                    transcript_path,
                ) {
                    return (ChildLifecycleState::cancelled(), false);
                }
                return (ChildLifecycleState::running(), true);
            }
            return (ChildLifecycleState::completed(), false);
        }

        // 3. Global stop notice in parent inbox (server restart or user force cancellation).
        if self.is_stopped_by_notice(
            child_id,
            child_messages,
            child_read_receipts,
            parent_inbox.stopped_at_ms,
            transcript_path,
        ) {
            return (ChildLifecycleState::cancelled(), false);
        }

        // 4. Child report in parent inbox + read.json + re-instruction check.
        if let Some(report) = parent_inbox.reported.get(child_id) {
            let re_instructed =
                instructed_since_report(report.latest_ts_ms, child_messages, parent_id, child_id);
            let unread_wake = has_unread_waking_message(child_messages, child_read_receipts);
            let has_live_bg = self
                .children
                .get(child_id)
                .is_some_and(|c| !c.live_background_tasks.is_empty());
            if !re_instructed
                && !unread_wake
                && !has_live_bg
                && !self.has_descendant_at_work(child_id, 0)
            {
                let _ = report.read;
                return (ChildLifecycleState::completed(), false);
            }
        }

        // 5. If this child was already settled at the end of a previous turn, do not
        // resurrect it on Turn 2 unless its transcript grew or its inbox received new messages.
        if let Some(existing) = self.children.get(child_id)
            && let Some((settled_fp, settled_inbox_count)) = existing.settled_snapshot
            && settled_fp == next_fp
            && settled_inbox_count == child_messages.len()
        {
            return (existing.lifecycle.clone(), false);
        }

        (ChildLifecycleState::running(), true)
    }

    fn is_stopped_by_notice(
        &self,
        child_id: &str,
        child_messages: &[InboxMessage],
        child_read_receipts: &HashMap<String, bool>,
        stopped_at_ms: Option<i64>,
        transcript_path: Option<&Path>,
    ) -> bool {
        let Some(stopped_at) = stopped_at_ms else {
            return false;
        };
        let stopped_second = (stopped_at / 1000) * 1000;
        let woken_since = child_messages.iter().any(|msg| {
            msg.priority.as_deref() != Some(LOW_PRIORITY_MESSAGE)
                && msg.timestamp_ms.unwrap_or(i64::MAX) >= stopped_second
        });
        if woken_since {
            return false;
        }
        if has_unread_waking_message(child_messages, child_read_receipts) {
            return false;
        }
        let last_step_ts = self
            .children
            .get(child_id)
            .and_then(|c| c.last_step_timestamp_ms)
            .or_else(|| transcript_path.and_then(read_last_transcript_timestamp_ms));
        match last_step_ts {
            Some(ts) => ts < stopped_second,
            None => {
                // No transcript steps recorded yet; consider stopped if all known inbox
                // messages predate the stop notice.
                !child_messages.is_empty()
                    && child_messages
                        .iter()
                        .all(|m| m.timestamp_ms.is_some_and(|ts| ts < stopped_second))
            }
        }
    }

    fn has_descendant_at_work(&self, parent_id: &str, depth: usize) -> bool {
        if depth >= 4 || !is_safe_session_id(parent_id) {
            return false;
        }
        let Some(subagents_dir) = safe_path_under(
            &self.brain_root,
            &[parent_id, ".system_generated", "subagents"],
            true,
        ) else {
            return false;
        };
        let Ok(entries) = std::fs::read_dir(&subagents_dir) else {
            return false;
        };
        let mut parent_inbox: Option<ParentInboxSummary> = None;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|e| e.to_str()) != Some("json") {
                continue;
            }
            let Some(doc) = read_json_file(&path) else {
                continue;
            };
            if map_explicit_terminal_state(doc["state"].as_str()).is_some() {
                continue;
            }
            let fallback_id = path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or_default();
            let child_id = doc["conversationId"]
                .as_str()
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .unwrap_or(fallback_id);
            if !is_safe_session_id(child_id) {
                continue;
            }
            let inbox =
                parent_inbox.get_or_insert_with(|| self.read_parent_inbox_summary(parent_id));
            let (child_messages, child_receipts) = self.read_inbox_with_receipts(child_id);
            let transcript_path = self.safe_transcript_path(child_id);
            if self.is_stopped_by_notice(
                child_id,
                &child_messages,
                &child_receipts,
                inbox.stopped_at_ms,
                transcript_path.as_deref(),
            ) {
                continue;
            }
            let working = match inbox.reported.get(child_id) {
                None => true,
                Some(report) => {
                    instructed_since_report(
                        report.latest_ts_ms,
                        &child_messages,
                        parent_id,
                        child_id,
                    ) || has_unread_waking_message(&child_messages, &child_receipts)
                        || self.has_descendant_at_work(child_id, depth + 1)
                }
            };
            if working {
                return true;
            }
        }
        false
    }

    fn read_parent_inbox_summary(&self, parent_id: &str) -> ParentInboxSummary {
        let (messages, receipts) = self.read_inbox_with_receipts(parent_id);
        let mut summary = ParentInboxSummary::default();
        for msg in messages {
            if is_stop_notice(&msg) {
                if let Some(ts) = msg.timestamp_ms {
                    summary.stopped_at_ms =
                        Some(summary.stopped_at_ms.map_or(ts, |prev| prev.max(ts)));
                }
                continue;
            }
            let child_id = if msg.sender == "system" {
                msg.source_conversation_id.as_deref()
            } else {
                Some(msg.sender.as_str())
            };
            let Some(child_id) = child_id.filter(|id| !id.is_empty() && *id != parent_id) else {
                continue;
            };
            let ts = msg.timestamp_ms.unwrap_or(i64::MAX);
            let is_read = msg
                .id
                .as_deref()
                .and_then(|id| receipts.get(id))
                .copied()
                .unwrap_or(false)
                || receipts.get(&msg.stem).copied().unwrap_or(false);
            summary
                .reported
                .entry(child_id.to_owned())
                .and_modify(|existing| {
                    if ts >= existing.latest_ts_ms {
                        existing.latest_ts_ms = ts;
                        existing.read = is_read;
                    }
                })
                .or_insert(ParentChildReport {
                    latest_ts_ms: ts,
                    read: is_read,
                });
        }
        summary
    }

    fn read_swarm_members(&self, parent_id: &str) -> HashMap<String, DiskSwarmMember> {
        let mut out = HashMap::new();
        let Some(path) = safe_path_under(
            &self.brain_root,
            &[parent_id, ".system_generated", "swarm", "members.json"],
            false,
        ) else {
            return out;
        };
        let Some(doc) = read_json_file(&path) else {
            return out;
        };
        let Some(members) = doc["members"].as_object() else {
            return out;
        };
        for (name, member) in members {
            let Some(conv_id) = member["conversation_id"]
                .as_str()
                .map(str::trim)
                .filter(|id| *id != parent_id && is_safe_session_id(id))
            else {
                continue;
            };
            let role = member["role"].as_str().unwrap_or("worker");
            if role == "coordinator" {
                continue;
            }
            let desired_state = member["desired_state"].as_str();
            let phase = member["phase"].as_str();
            let wake_mode = member["wake_mode"].as_str();
            let killed = member["killed"].as_bool() == Some(true)
                || desired_state == Some("KILLED")
                || phase == Some("KILLED");
            let stopped = desired_state == Some("STOPPED") || phase == Some("STOPPED");
            let parked = matches!(wake_mode, Some("mentions" | "anything"));
            let working = !killed
                && !stopped
                && wake_mode == Some("working")
                && matches!(desired_state, None | Some("RUNNING"))
                && matches!(phase, None | Some("RUNNING"));
            out.insert(
                conv_id.to_owned(),
                DiskSwarmMember {
                    name: name.clone(),
                    killed,
                    parked,
                    stopped,
                    working,
                },
            );
        }
        out
    }

    fn read_inbox_with_receipts(
        &self,
        session_id: &str,
    ) -> (Vec<InboxMessage>, HashMap<String, bool>) {
        let Some(inbox_dir) = safe_path_under(
            &self.brain_root,
            &[session_id, ".system_generated", "messages"],
            true,
        ) else {
            return (Vec::new(), HashMap::new());
        };
        read_inbox_dir(&inbox_dir)
    }

    /// Transitions any still-alive Antigravity subagents to `completed` once the
    /// root `session/prompt` RPC has completed, so child mirrors settle cleanly.
    pub(super) fn settle_alive_as_idle(&mut self) -> Vec<(String, Value)> {
        let mut updates = Vec::new();
        let brain_root = self.brain_root.clone();
        for (child_id, child) in &mut self.children {
            if child.alive {
                child.alive = false;
                child.lifecycle = match child.last_error_message.clone() {
                    Some(msg) => ChildLifecycleState::failed(Some(msg)),
                    None => ChildLifecycleState::completed(),
                };
                let fp = safe_path_under(
                    &brain_root,
                    &[child_id, ".system_generated", "logs", "transcript.jsonl"],
                    false,
                )
                .and_then(|p| file_fingerprint(&p));
                let inbox_count = safe_path_under(
                    &brain_root,
                    &[child_id, ".system_generated", "messages"],
                    true,
                )
                .map(|dir| read_inbox_dir(&dir).0.len())
                .unwrap_or(0);
                child.settled_snapshot = Some((fp, inbox_count));

                let mut payload = json!({
                    "sessionUpdate": "subagent_update",
                    "sessionId": child_id,
                    "title": child.title,
                    "state": child.lifecycle.to_acp_value(),
                });
                if let Some(description) = &child.description {
                    payload["description"] = json!(description);
                }
                updates.push((child.parent_id.clone(), payload));
            }
        }
        updates
    }

    fn safe_transcript_path(&self, session_id: &str) -> Option<PathBuf> {
        if !is_safe_session_id(session_id) {
            return None;
        }
        safe_path_under(
            &self.brain_root,
            &[session_id, ".system_generated", "logs", "transcript.jsonl"],
            false,
        )
    }
}

fn is_explicit_terminal_disk_state(
    raw_state: Option<&str>,
    swarm_member: Option<&DiskSwarmMember>,
) -> bool {
    map_explicit_terminal_state(raw_state).is_some()
        || swarm_member.is_some_and(|m| m.killed || m.stopped)
}

fn map_explicit_terminal_state(raw: Option<&str>) -> Option<ChildLifecycleState> {
    match raw.map(str::trim).unwrap_or_default() {
        "SUBAGENT_STATE_KILLED" | "SUBAGENT_STATE_COMPLETED" | "SUBAGENT_STATE_DONE" => {
            Some(ChildLifecycleState::completed())
        }
        "SUBAGENT_STATE_FAILED" | "SUBAGENT_STATE_ERROR" => Some(ChildLifecycleState::failed(None)),
        "SUBAGENT_STATE_CANCELLED" | "SUBAGENT_STATE_CANCELED" => {
            Some(ChildLifecycleState::cancelled())
        }
        _ => None,
    }
}

fn is_stop_notice(msg: &InboxMessage) -> bool {
    msg.sender == "system"
        && msg.content.as_deref().is_some_and(|text| {
            text.starts_with("[Notice]")
                && STOP_NOTICE_REASONS
                    .iter()
                    .any(|reason| text.contains(reason))
        })
}

fn instructed_since_report(
    last_report_ts_ms: i64,
    child_messages: &[InboxMessage],
    parent_id: &str,
    child_id: &str,
) -> bool {
    child_messages.iter().any(|msg| {
        msg.sender == parent_id
            && msg.recipient.as_deref() == Some(child_id)
            && msg.timestamp_ms.unwrap_or(i64::MIN) > last_report_ts_ms
    })
}

fn has_unread_waking_message(messages: &[InboxMessage], receipts: &HashMap<String, bool>) -> bool {
    messages.iter().any(|msg| {
        if msg.priority.as_deref() != Some(HIGH_PRIORITY_MESSAGE) {
            return false;
        }
        let read_by_stem = receipts.get(&msg.stem).copied().unwrap_or(false);
        let read_by_id = msg
            .id
            .as_deref()
            .and_then(|id| receipts.get(id))
            .copied()
            .unwrap_or(false);
        !read_by_stem && !read_by_id
    })
}

fn parse_child_transcript_line(
    child_id: &str,
    child: &mut TrackedChild,
    line: &str,
    out: &mut Vec<(String, Value)>,
) {
    let Ok(entry) = serde_json::from_str::<Value>(line) else {
        return;
    };
    if let Some(ts) = entry["created_at"].as_str().and_then(parse_rfc3339_ms) {
        child.last_step_timestamp_ms =
            Some(child.last_step_timestamp_ms.map_or(ts, |prev| prev.max(ts)));
    }
    let step_type = entry["type"].as_str().unwrap_or_default();
    if step_type == "CHECKPOINT" {
        // Checkpoints do not break tool call -> result pairing.
        return;
    }

    let step_prefix = entry["step_index"]
        .as_u64()
        .map(|idx| format!("step:{idx}"))
        .unwrap_or_else(|| {
            child.next_message_seq += 1;
            format!("seq:{}", child.next_message_seq)
        });

    match step_type {
        "PLANNER_RESPONSE" => {
            // Clear any unmatched pending tools from an earlier turn boundary.
            child.pending_tools.clear();
            let is_error_status = entry["status"].as_str().is_some_and(|s| {
                map_tool_result_status(&s.trim().to_ascii_uppercase()) == "failed"
            });
            if !is_error_status && entry["error"].as_str().is_none_or(|s| s.trim().is_empty()) {
                child.last_error_message = None;
            }
            if let Some(thinking) = entry["thinking"]
                .as_str()
                .filter(|text| !text.trim().is_empty())
            {
                out.push((
                    child_id.to_owned(),
                    json!({
                        "sessionUpdate": "agent_thought",
                        "messageId": format!("{step_prefix}:thought"),
                        "content": [{ "type": "text", "text": thinking }],
                    }),
                ));
            }
            if let Some(tool_calls) = entry["tool_calls"].as_array() {
                for tc in tool_calls {
                    let name = tc["name"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .unwrap_or("tool");
                    child.next_tool_seq += 1;
                    let call_id = tc["id"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(|| format!("agy-child:{child_id}:{}", child.next_tool_seq));
                    let decoded_args = decode_tool_arguments(tc.get("args"));
                    let wrapped_agena_fn = name
                        .eq_ignore_ascii_case("call_mcp_tool")
                        .then(|| extract_call_mcp_tool_agena_function_from_args(&decoded_args))
                        .flatten();
                    let is_agena_mcp =
                        is_injected_agena_mcp_tool_name(name) || wrapped_agena_fn.is_some();
                    if is_agena_mcp {
                        let mcp_function = wrapped_agena_fn
                            .unwrap_or_else(|| extract_agena_mcp_function_name(name));
                        let target_tool = extract_target_tool_from_args(&decoded_args)
                            .as_deref()
                            .and_then(normalize_agena_target_tool);
                        child.next_mcp_hint_seq += 1;
                        if child.recent_mcp_hints.len() >= MAX_MCP_HINTS_PER_CHILD {
                            child.recent_mcp_hints.pop_front();
                        }
                        child.recent_mcp_hints.push_back(AntigravityMcpHint {
                            seq: child.next_mcp_hint_seq,
                            mcp_function,
                            target_tool,
                        });
                    } else {
                        let update = build_tool_call_update(&call_id, name, &decoded_args);
                        out.push((child_id.to_owned(), update));
                    }
                    child.pending_tools.push_back(PendingChildTool {
                        call_id,
                        tool_name: name.to_owned(),
                        is_agena_mcp,
                    });
                }
            }
            if let Some(content) = entry["content"]
                .as_str()
                .filter(|text| !text.trim().is_empty())
            {
                out.push((
                    child_id.to_owned(),
                    json!({
                        "sessionUpdate": "agent_message",
                        "messageId": format!("{step_prefix}:message"),
                        "content": [{ "type": "text", "text": content }],
                    }),
                ));
            }
        }
        "SYSTEM_MESSAGE" => {
            child.pending_tools.clear();
            let content = entry["content"].as_str();
            if let Some(text) = content
                && let Some(task_id) = finished_background_task(text)
                && let Some(call_id) = child.live_background_tasks.remove(&task_id)
            {
                let cleaned = clean_tool_result_content(Some(text)).unwrap_or_default();
                let bounded = truncate_chars(&cleaned, MAX_TOOL_OUTPUT_CHARS);
                let mut update = json!({
                    "sessionUpdate": "tool_call_update",
                    "toolCallId": call_id,
                    "status": "completed",
                });
                if !bounded.is_empty() {
                    update["content"] = json!([{
                        "type": "content",
                        "content": { "type": "text", "text": bounded },
                    }]);
                }
                out.push((child_id.to_owned(), update));
                return;
            }
            // Skip step 0 launch envelope wrapping the initial prompt already sent.
            let is_step_zero = entry["step_index"].as_u64() == Some(0);
            if is_step_zero {
                let launch = child.initial_prompt.as_deref().map(str::trim).unwrap_or("");
                if launch.is_empty() || content.is_some_and(|c| c.contains(launch)) {
                    return;
                }
            }
            if let Some(delivered) = extract_delivered_system_message(content) {
                child.last_error_message = None;
                out.push((
                    child_id.to_owned(),
                    json!({
                        "sessionUpdate": "user_message",
                        "messageId": format!("{step_prefix}:user"),
                        "content": [{ "type": "text", "text": delivered }],
                    }),
                ));
            }
        }
        "USER_INPUT" => {
            child.pending_tools.clear();
            if let Some(text) = entry["content"]
                .as_str()
                .map(str::trim)
                .filter(|text| !text.is_empty())
            {
                child.last_error_message = None;
                out.push((
                    child_id.to_owned(),
                    json!({
                        "sessionUpdate": "user_message",
                        "messageId": format!("{step_prefix}:user"),
                        "content": [{ "type": "text", "text": text }],
                    }),
                ));
            }
        }
        "ERROR_MESSAGE" => {
            child.pending_tools.clear();
            let message = entry["error"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .or_else(|| {
                    entry["content"]
                        .as_str()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                });
            if let Some(msg) = message {
                let bounded = truncate_chars(msg, MAX_TOOL_OUTPUT_CHARS);
                child.last_error_message = Some(truncate_chars(msg, 512));
                out.push((
                    child_id.to_owned(),
                    json!({
                        "sessionUpdate": "notice",
                        "severity": "error",
                        "title": "Subagent error",
                        "description": bounded,
                    }),
                ));
            }
        }
        _ => {
            // Tool result step (e.g., GENERIC) paired with pending_tools (prefer
            // explicit tool_call_id match for out-of-order parallel tool calls).
            let explicit_id = entry["tool_call_id"]
                .as_str()
                .or_else(|| entry["toolCallId"].as_str())
                .or_else(|| entry["id"].as_str())
                .map(str::trim)
                .filter(|id| !id.is_empty());
            let matched = explicit_id
                .and_then(|id| child.pending_tools.iter().position(|p| p.call_id == id))
                .and_then(|idx| child.pending_tools.remove(idx))
                .or_else(|| child.pending_tools.pop_front());
            if let Some(pending) = matched {
                let raw_status = entry["status"]
                    .as_str()
                    .unwrap_or_default()
                    .trim()
                    .to_ascii_uppercase();
                let status = map_tool_result_status(&raw_status);
                let raw_content = entry["content"].as_str();
                let cleaned_content = clean_tool_result_content(raw_content);
                let error_text = entry["error"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned);

                // Track background run_command / manage_task lifecycle.
                if pending.tool_name.eq_ignore_ascii_case("manage_task")
                    && let Some(cancelled_id) = raw_content.and_then(cancelled_background_task)
                    && let Some(bg_call_id) = child.live_background_tasks.remove(&cancelled_id)
                {
                    out.push((
                        child_id.to_owned(),
                        json!({
                            "sessionUpdate": "tool_call_update",
                            "toolCallId": bg_call_id,
                            "status": "cancelled",
                        }),
                    ));
                }
                if status == "in_progress"
                    && let Some(task_id) = raw_content.and_then(started_background_task)
                {
                    child
                        .live_background_tasks
                        .insert(task_id, pending.call_id.clone());
                }

                if !pending.is_agena_mcp {
                    let output_text = if status == "failed" {
                        error_text.or(cleaned_content)
                    } else {
                        cleaned_content.or(error_text)
                    };
                    let mut update = json!({
                        "sessionUpdate": "tool_call_update",
                        "toolCallId": pending.call_id,
                        "status": status,
                    });
                    if let Some(text) = output_text.filter(|t| !t.is_empty()) {
                        let bounded_text = truncate_chars(&text, MAX_TOOL_OUTPUT_CHARS);
                        update["content"] = json!([{
                            "type": "content",
                            "content": { "type": "text", "text": bounded_text },
                        }]);
                    }
                    out.push((child_id.to_owned(), update));
                }
            } else if entry["status"]
                .as_str()
                .is_some_and(|s| s.trim().eq_ignore_ascii_case("ERROR"))
            {
                let message = entry["error"]
                    .as_str()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .or_else(|| clean_tool_result_content(entry["content"].as_str()));
                if let Some(msg) = message {
                    let bounded = truncate_chars(&msg, MAX_TOOL_OUTPUT_CHARS);
                    child.last_error_message = Some(truncate_chars(&msg, 512));
                    out.push((
                        child_id.to_owned(),
                        json!({
                            "sessionUpdate": "notice",
                            "severity": "error",
                            "title": "Subagent error",
                            "description": bounded,
                        }),
                    ));
                }
            }
        }
    }
}

fn map_tool_result_status(raw_status_upper: &str) -> &'static str {
    if raw_status_upper == "ERROR"
        || raw_status_upper == "FAILED"
        || raw_status_upper == "INVALID"
        || raw_status_upper.contains("ERROR")
        || raw_status_upper.contains("FAIL")
    {
        "failed"
    } else if raw_status_upper == "CANCELLED"
        || raw_status_upper == "CANCELED"
        || raw_status_upper.contains("CANCEL")
    {
        "cancelled"
    } else if matches!(raw_status_upper, "RUNNING" | "PENDING" | "IN_PROGRESS") {
        "in_progress"
    } else {
        "completed"
    }
}

fn decode_tool_arguments(args: Option<&Value>) -> Value {
    match args {
        Some(Value::Object(map)) => {
            let mut decoded = Map::with_capacity(map.len());
            for (key, value) in map {
                let next = match value {
                    Value::String(s) => serde_json::from_str::<Value>(s)
                        .unwrap_or_else(|_| Value::String(s.clone())),
                    other => other.clone(),
                };
                decoded.insert(key.clone(), next);
            }
            Value::Object(decoded)
        }
        Some(Value::String(s)) => {
            serde_json::from_str::<Value>(s).unwrap_or_else(|_| Value::String(s.clone()))
        }
        Some(other) => other.clone(),
        None => json!({}),
    }
}

fn build_tool_call_update(call_id: &str, name: &str, args: &Value) -> Value {
    let lower = name.to_ascii_lowercase();
    let kind = infer_tool_kind(name);
    let obj = args.as_object();
    let tool_summary = string_field(obj, &["toolSummary"]);

    let mut title = tool_summary.clone().unwrap_or_else(|| name.to_owned());
    let mut locations: Option<Vec<Value>> = None;
    let mut content: Option<Vec<Value>> = None;

    if matches!(
        lower.as_str(),
        "read_file" | "view_file" | "view_file_outline" | "view_code_item" | "list_dir"
    ) {
        if let Some(path) = string_field(
            obj,
            &[
                "Path",
                "AbsolutePath",
                "File",
                "DirectoryPath",
                "path",
                "file_path",
                "filePath",
            ],
        ) {
            locations = Some(vec![json!({ "path": path })]);
        }
    } else if matches!(
        lower.as_str(),
        "edit_file"
            | "write_file"
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
    ) {
        if let Some(path) = string_field(
            obj,
            &[
                "Path",
                "TargetFile",
                "AbsolutePath",
                "path",
                "file_path",
                "filePath",
            ],
        ) {
            locations = Some(vec![json!({ "path": path })]);
            let old_text =
                raw_string_field(obj, &["Target", "TargetContent", "old_str", "oldText"]);
            let new_text = raw_string_field(
                obj,
                &[
                    "Replacement",
                    "ReplacementContent",
                    "Content",
                    "CodeContent",
                    "new_str",
                    "newText",
                ],
            );
            if let Some(new_text) = new_text {
                let mut diff = json!({
                    "type": "diff",
                    "path": path,
                    "newText": truncate_chars(new_text, MAX_TOOL_OUTPUT_CHARS),
                });
                if let Some(old_text) = old_text {
                    diff["oldText"] = json!(truncate_chars(old_text, MAX_TOOL_OUTPUT_CHARS));
                }
                content = Some(vec![diff]);
            }
        }
    } else if matches!(lower.as_str(), "run_command" | "bash" | "shell") {
        if tool_summary.is_none()
            && let Some(cmd) = string_field(
                obj,
                &["CommandLine", "command_line", "commandLine", "command"],
            )
        {
            title = truncate_chars(&cmd, 240);
        }
    } else if matches!(
        lower.as_str(),
        "grep_search" | "find_by_name" | "glob" | "ripgrep"
    ) {
        if let Some(path) = string_field(
            obj,
            &[
                "SearchPath",
                "SearchDirectory",
                "DirectoryPath",
                "path",
                "Path",
            ],
        ) {
            locations = Some(vec![json!({ "path": path })]);
        }
    } else if matches!(lower.as_str(), "read_url_content" | "fetch_url")
        && let Some(url) = string_field(obj, &["Url", "url", "URL"])
    {
        locations = Some(vec![json!({ "path": url })]);
    }

    let mut update = json!({
        "sessionUpdate": "tool_call",
        "toolCallId": call_id,
        "title": title,
        "name": name,
        "kind": kind,
        "status": "in_progress",
        "rawInput": args,
    });
    if let Some(locs) = locations {
        update["locations"] = Value::Array(locs);
    }
    if let Some(items) = content {
        update["content"] = Value::Array(items);
    }
    update
}

fn string_field(map: Option<&Map<String, Value>>, keys: &[&str]) -> Option<String> {
    let map = map?;
    for key in keys {
        if let Some(text) = map
            .get(*key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            return Some(text.to_owned());
        }
    }
    None
}

fn raw_string_field<'a>(map: Option<&'a Map<String, Value>>, keys: &[&str]) -> Option<&'a str> {
    let map = map?;
    for key in keys {
        if let Some(text) = map.get(*key).and_then(Value::as_str) {
            return Some(text);
        }
    }
    None
}

/// Strips Antigravity's repeated `Created At:` / `Completed At:` header lines from `GENERIC` outputs.
fn clean_tool_result_content(content: Option<&str>) -> Option<String> {
    let content = content?;
    let lines: Vec<&str> = content.lines().collect();
    let mut index = 0;
    while index < lines.len() {
        let line = lines[index];
        if line.starts_with("Created At:") || line.starts_with("Completed At:") {
            index += 1;
        } else {
            break;
        }
    }
    let cleaned = lines[index..].join("\n").trim().to_owned();
    (!cleaned.is_empty()).then_some(cleaned)
}

/// Extracts the delivered body from an inter-agent
/// `<SYSTEM_MESSAGE>\n[Message] ... content=...</SYSTEM_MESSAGE>`.
fn extract_delivered_system_message(content: Option<&str>) -> Option<String> {
    let content = content?;
    let inner = delivered_system_message_body(content).or_else(|| {
        content
            .trim_start()
            .starts_with("[Message]")
            .then(|| content.trim())
    })?;
    let marker = " content=";
    let idx = inner.find(marker)?;
    let body = inner[idx + marker.len()..].trim();
    (!body.is_empty()).then(|| body.to_owned())
}

fn delivered_system_message_body(content: &str) -> Option<&str> {
    const OPEN: &str = "<SYSTEM_MESSAGE>";
    const CLOSE: &str = "</SYSTEM_MESSAGE>";
    let mut search_from = 0;
    while let Some(rel) = content[search_from..].find(OPEN) {
        let open = search_from + rel;
        let mut cursor = open + OPEN.len();
        let bytes = content.as_bytes();
        let mut saw_newline = false;
        while cursor < bytes.len() && bytes[cursor].is_ascii_whitespace() {
            if bytes[cursor] == b'\n' {
                saw_newline = true;
            }
            cursor += 1;
        }
        if saw_newline && content[cursor..].starts_with("[Message]") {
            let end = content[cursor..]
                .find(CLOSE)
                .map_or(content.len(), |off| cursor + off);
            return Some(content[cursor..end].trim());
        }
        search_from = open + 1;
    }
    None
}

fn started_background_task(content: &str) -> Option<String> {
    const PREFIX: &str = "Tool is running as a background task with task id: ";
    for line in content.lines() {
        if let Some(rest) = line.strip_prefix(PREFIX) {
            let task_id = rest.trim();
            if !task_id.is_empty() && !task_id.chars().any(char::is_whitespace) {
                return Some(task_id.to_owned());
            }
        }
    }
    None
}

fn finished_background_task(content: &str) -> Option<String> {
    let start = if content.starts_with("[Message] ") {
        0
    } else {
        content.find("\n[Message] ")? + 1
    };
    let rest = &content[start..];
    let header = rest.lines().next()?;
    let content_at = header.find(" content=")?;
    let sender = header[..content_at]
        .split(' ')
        .find_map(|field| field.strip_prefix("sender="))?;
    let body = &header[content_at + " content=".len()..];
    let after_prefix = body.strip_prefix("Task id \"")?;
    let end_quote = after_prefix.find("\" finished with result:")?;
    let task_id = &after_prefix[..end_quote];
    (!task_id.is_empty() && task_id == sender).then(|| task_id.to_owned())
}

fn cancelled_background_task(content: &str) -> Option<String> {
    let cleaned = clean_tool_result_content(Some(content))?;
    let after_prefix = cleaned.strip_prefix("Task \"")?;
    let task_id = after_prefix.strip_suffix("\" cancelled.")?;
    (!task_id.is_empty()).then(|| task_id.to_owned())
}

fn normalize_agena_target_tool(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let stripped = trimmed
        .strip_prefix("mcp__agena__")
        .or_else(|| trimmed.strip_prefix("mcp_agena_"))
        .or_else(|| trimmed.strip_prefix("agena."))
        .unwrap_or(trimmed);
    (!stripped.is_empty()).then(|| stripped.to_owned())
}

fn extract_agena_mcp_function_name(name: &str) -> String {
    if let Some((_, func)) = name.rsplit_once("__") {
        return func.to_owned();
    }
    for candidate in ["tools_call", "tools_help", "tools_list", "plugins_list"] {
        if name.ends_with(candidate) {
            return candidate.to_owned();
        }
    }
    name.to_owned()
}

fn infer_tool_kind(name: &str) -> &'static str {
    let lower = name.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "read_file" | "view_file" | "view_file_outline" | "view_code_item" | "list_dir"
    ) || lower.contains("read")
        || lower.contains("view")
        || lower.contains("list")
    {
        "read"
    } else if matches!(
        lower.as_str(),
        "edit_file"
            | "write_file"
            | "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
    ) || lower.contains("write")
        || lower.contains("edit")
        || lower.contains("replace")
    {
        "edit"
    } else if matches!(
        lower.as_str(),
        "grep_search" | "find_by_name" | "glob" | "ripgrep" | "search_web" | "web_search"
    ) || lower.contains("grep")
        || lower.contains("search")
        || lower.contains("find")
    {
        "search"
    } else if matches!(lower.as_str(), "read_url_content" | "fetch_url") {
        "fetch"
    } else if matches!(lower.as_str(), "run_command" | "bash" | "shell")
        || lower.contains("command")
        || lower.contains("exec")
    {
        "execute"
    } else {
        "other"
    }
}

fn is_safe_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 256
        && id != "."
        && id != ".."
        && !id.contains('/')
        && !id.contains('\\')
        && !id.chars().any(char::is_control)
}

fn swarm_role_label(descriptor_role: Option<&str>) -> Option<String> {
    let trimmed = descriptor_role?.trim();
    let inner = trimmed
        .strip_prefix("Swarm Worker (")
        .and_then(|rest| rest.strip_suffix(')'))?
        .trim();
    (!inner.is_empty()).then(|| format!("@{inner}"))
}

fn extract_child_title(
    doc: Option<&Value>,
    swarm_member: Option<&DiskSwarmMember>,
    fallback: &str,
) -> String {
    if let Some(doc) = doc {
        let raw_role = doc
            .pointer("/subagentDescriptor/role")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty());
        if let Some(swarm_label) = swarm_role_label(raw_role) {
            return swarm_label;
        }
        if let Some(role) = raw_role {
            return role.to_owned();
        }
        if let Some(type_name) = doc
            .pointer("/subagentDescriptor/typeName")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty() && !value.eq_ignore_ascii_case("self"))
        {
            return type_name.to_owned();
        }
    }
    if let Some(member) = swarm_member {
        return format!("@{}", member.name);
    }
    fallback.to_owned()
}

fn read_inbox_dir(inbox_dir: &Path) -> (Vec<InboxMessage>, HashMap<String, bool>) {
    let Ok(entries) = std::fs::read_dir(inbox_dir) else {
        return (Vec::new(), HashMap::new());
    };
    let mut receipts = HashMap::new();
    let mut messages = Vec::new();
    let mut file_count = 0usize;

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(meta) = std::fs::symlink_metadata(&path) else {
            continue;
        };
        // Ignore symlinks and subdirectories (such as `undelivered/`).
        if meta.file_type().is_symlink() || !meta.is_file() {
            continue;
        }
        let Some(file_name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !file_name.ends_with(".json") {
            continue;
        }
        if file_name == "read.json" {
            if let Some(Value::Object(map)) = read_json_file(&path) {
                for (k, v) in map {
                    if let Some(flag) = v.as_bool() {
                        receipts.insert(k, flag);
                    }
                }
            }
            continue;
        }
        file_count += 1;
        if file_count > MAX_INBOX_FILES {
            break;
        }
        let Some(doc) = read_json_file(&path) else {
            continue;
        };
        let stem = file_name
            .strip_suffix(".json")
            .unwrap_or(file_name)
            .to_owned();
        let sender = doc["sender"].as_str().unwrap_or_default().to_owned();
        let recipient = doc["recipient"].as_str().map(str::to_owned);
        let id = doc["id"]
            .as_str()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let timestamp_ms = doc["timestamp"].as_str().and_then(parse_rfc3339_ms);
        let priority = doc["priority"].as_str().map(str::to_owned);
        let content = doc["content"].as_str().map(str::to_owned);
        let source_conversation_id = doc
            .pointer("/sourceMetadata/conversationId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let tool_conversation_id = doc
            .pointer("/sourceMetadata/tool/conversationId")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let tool_call_id = doc
            .pointer("/sourceMetadata/tool/toolCall/id")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let tool_call_name = doc
            .pointer("/sourceMetadata/tool/toolCall/name")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        messages.push(InboxMessage {
            id,
            stem,
            sender,
            recipient,
            timestamp_ms,
            priority,
            content,
            source_conversation_id,
            tool_conversation_id,
            tool_call_id,
            tool_call_name,
        });
    }

    // Sort chronologically by timestamp (undated last), with stem as deterministic tie-breaker.
    messages.sort_by(|a, b| {
        a.timestamp_ms
            .unwrap_or(i64::MAX)
            .cmp(&b.timestamp_ms.unwrap_or(i64::MAX))
            .then_with(|| a.stem.cmp(&b.stem))
    });

    (messages, receipts)
}

fn is_launch_tool_name(name: Option<&str>) -> bool {
    matches!(name, Some("invoke_subagent" | "swarm"))
}

fn extract_launch_from_messages(
    messages: &[InboxMessage],
    parent_id: &str,
    child_id: &str,
) -> (Option<String>, Option<String>) {
    let mut prompt = None;
    let mut parent_tool_call_id = None;

    for msg in messages {
        // Must target this child specifically (never OR with sender).
        if msg.recipient.as_deref() != Some(child_id) {
            continue;
        }
        if msg.sender != parent_id {
            continue;
        }
        if msg
            .tool_conversation_id
            .as_deref()
            .is_some_and(|cid| cid != parent_id)
        {
            continue;
        }
        if !is_launch_tool_name(msg.tool_call_name.as_deref()) {
            continue;
        }
        if prompt.is_none()
            && let Some(content) = msg
                .content
                .as_deref()
                .map(str::trim)
                .filter(|value| !value.is_empty())
        {
            prompt = Some(content.to_owned());
        }
        if parent_tool_call_id.is_none() && msg.tool_call_id.is_some() {
            parent_tool_call_id = msg.tool_call_id.clone();
        }
        if prompt.is_some() && parent_tool_call_id.is_some() {
            break;
        }
    }

    (prompt, parent_tool_call_id)
}

fn parse_rfc3339_ms(raw: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(raw.trim())
        .ok()
        .map(|dt| dt.timestamp_millis())
}

fn summarize_prompt(prompt: &str) -> String {
    let first_line = prompt
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or(prompt.trim());
    truncate_chars(first_line, 240)
}

fn truncate_chars(text: &str, max_chars: usize) -> String {
    let mut chars = text.chars();
    let collected: String = chars.by_ref().take(max_chars).collect();
    if chars.next().is_some() {
        format!("{collected}…")
    } else {
        collected
    }
}

/// Resolves a relative path segment-by-segment under `base`, rejecting any symlink
/// component or path traversal segment.
fn safe_path_under(base: &Path, segments: &[&str], expect_dir: bool) -> Option<PathBuf> {
    let base_meta = std::fs::symlink_metadata(base).ok()?;
    if base_meta.file_type().is_symlink() || !base_meta.is_dir() {
        return None;
    }
    let mut current = base.to_path_buf();
    for (idx, seg) in segments.iter().enumerate() {
        if !is_safe_session_id(seg) {
            return None;
        }
        current.push(seg);
        let meta = std::fs::symlink_metadata(&current).ok()?;
        if meta.file_type().is_symlink() {
            return None;
        }
        let is_last = idx + 1 == segments.len();
        if is_last {
            if expect_dir && !meta.is_dir() {
                return None;
            }
            if !expect_dir && !meta.is_file() {
                return None;
            }
        } else if !meta.is_dir() {
            return None;
        }
    }
    Some(current)
}

fn file_fingerprint(path: &Path) -> Option<FileFingerprint> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    Some(FileFingerprint {
        len: meta.len(),
        modified: meta.modified().ok(),
    })
}

fn read_json_file(path: &Path) -> Option<Value> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() > MAX_JSON_FILE_BYTES as u64 {
        return None;
    }
    let file = File::open(path).ok()?;
    let mut raw = Vec::new();
    file.take(MAX_JSON_FILE_BYTES as u64 + 1)
        .read_to_end(&mut raw)
        .ok()?;
    if raw.len() > MAX_JSON_FILE_BYTES {
        return None;
    }
    serde_json::from_slice(&raw).ok()
}

fn read_last_transcript_timestamp_ms(path: &Path) -> Option<i64> {
    let meta = std::fs::symlink_metadata(path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() || meta.len() == 0 {
        return None;
    }
    let mut file = File::open(path).ok()?;
    let len = meta.len();
    let tail_len = len.min(64 * 1024);
    let start = len - tail_len;
    file.seek(SeekFrom::Start(start)).ok()?;
    let mut buf = vec![0u8; tail_len as usize];
    let n = file.read(&mut buf).ok()?;
    buf.truncate(n);
    let text = String::from_utf8_lossy(&buf);
    for line in text.lines().rev() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        if let Ok(entry) = serde_json::from_str::<Value>(trimmed)
            && let Some(ts) = entry["created_at"].as_str().and_then(parse_rfc3339_ms)
        {
            return Some(ts);
        }
    }
    None
}

fn read_new_jsonl_lines(path: &Path, offset: u64) -> (u64, Vec<String>) {
    let Ok(link_meta) = std::fs::symlink_metadata(path) else {
        return (offset, Vec::new());
    };
    if link_meta.file_type().is_symlink() || !link_meta.is_file() {
        return (offset, Vec::new());
    }
    let Ok(mut file) = File::open(path) else {
        return (offset, Vec::new());
    };
    let Ok(meta) = file.metadata() else {
        return (offset, Vec::new());
    };
    let len = meta.len();
    let start = if len < offset { 0 } else { offset };
    if len == start {
        return (start, Vec::new());
    }
    if file.seek(SeekFrom::Start(start)).is_err() {
        return (start, Vec::new());
    }
    let to_read = (len - start).min(MAX_TRANSCRIPT_READ_BYTES as u64) as usize;
    let mut buf = vec![0u8; to_read];
    let Ok(read_bytes) = file.read(&mut buf) else {
        return (start, Vec::new());
    };
    buf.truncate(read_bytes);
    let Some(last_nl) = buf.iter().rposition(|&b| b == b'\n') else {
        // If a single JSONL line exceeds MAX_TRANSCRIPT_READ_BYTES, advance past
        // its terminating newline so subsequent lines are never permanently wedged.
        if read_bytes == MAX_TRANSCRIPT_READ_BYTES && len - start > MAX_TRANSCRIPT_READ_BYTES as u64
        {
            let mut cursor = start + read_bytes as u64;
            let mut probe = vec![0u8; 64 * 1024];
            while cursor < len {
                let Ok(n) = file.read(&mut probe) else {
                    return (start, Vec::new());
                };
                if n == 0 {
                    break;
                }
                if let Some(pos) = probe[..n].iter().position(|&b| b == b'\n') {
                    return (cursor + pos as u64 + 1, Vec::new());
                }
                cursor += n as u64;
            }
        }
        // Wait until a complete line has been flushed to disk.
        return (start, Vec::new());
    };
    let complete = &buf[..=last_nl];
    let next_offset = start + complete.len() as u64;
    let text = String::from_utf8_lossy(complete);
    let lines = text
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    (next_offset, lines)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    fn write_json(path: &Path, value: &Value) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        std::fs::write(path, serde_json::to_vec(value).unwrap()).unwrap();
    }

    fn append_jsonl(path: &Path, entries: &[Value]) {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).unwrap();
        }
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
            .unwrap();
        for entry in entries {
            writeln!(f, "{entry}").unwrap();
        }
    }

    #[test]
    fn bridges_v2_state_object_double_encoded_args_and_terminal_ordering() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("antigravity-cli");
        let root_id = "root-session-1";
        let child_id = "child-session-1";
        let grandchild_id = "grandchild-session-1";

        // 1. Write root subagent registry + child inbox + child transcript with real agy double-encoded args
        write_json(
            &app_data
                .join("brain")
                .join(root_id)
                .join(".system_generated/subagents")
                .join(format!("{child_id}.json")),
            &json!({
                "conversationId": child_id,
                "subagentDescriptor": { "typeName": "self", "role": "Codebase Investigator" },
                "state": "SUBAGENT_STATE_ALIVE",
                "spawnStepIndex": 1
            }),
        );
        write_json(
            &app_data
                .join("brain")
                .join(child_id)
                .join(".system_generated/messages/001.json"),
            &json!({
                "sender": root_id,
                "recipient": child_id,
                "timestamp": "2026-12-14T10:00:00Z",
                "content": "Inspect the ACP runtime module.",
                "sourceMetadata": {
                    "tool": {
                        "conversationId": root_id,
                        "toolCall": {
                            "id": "call_invoke_1",
                            "name": "invoke_subagent"
                        }
                    }
                }
            }),
        );
        let child_transcript = app_data
            .join("brain")
            .join(child_id)
            .join(".system_generated/logs/transcript.jsonl");
        append_jsonl(
            &child_transcript,
            &[
                json!({
                    "step_index": 0,
                    "type": "SYSTEM_MESSAGE",
                    "created_at": "2026-12-14T10:00:01Z",
                    "content": "Launch envelope: Inspect the ACP runtime module."
                }),
                json!({
                    "step_index": 1,
                    "type": "PLANNER_RESPONSE",
                    "created_at": "2026-12-14T10:00:02Z",
                    "thinking": "Checking files first.",
                    "tool_calls": [
                        {
                            "id": "tc_1",
                            "name": "view_file",
                            "args": {
                                "AbsolutePath": "\"/repo/acp.rs\"",
                                "toolSummary": "\"Read acp.rs\""
                            }
                        },
                        {
                            "id": "tc_2",
                            "name": "mcp_agena_tools_call",
                            "args": {
                                "tool": "\"agena.fs.read\"",
                                "input": "{\"file_path\":\"acp.rs\"}"
                            }
                        }
                    ]
                }),
                json!({
                    "step_index": 2,
                    "type": "CHECKPOINT"
                }),
                json!({
                    "step_index": 3,
                    "type": "GENERIC",
                    "status": "DONE",
                    "content": "Created At: 2026-12-14T10:00:02Z\nCompleted At: 2026-12-14T10:00:03Z\nfile contents here"
                }),
                json!({
                    "step_index": 4,
                    "type": "GENERIC",
                    "status": "DONE",
                    "content": "mcp result"
                }),
            ],
        );

        // 2. Write nested grandchild under child
        write_json(
            &app_data
                .join("brain")
                .join(child_id)
                .join(".system_generated/subagents")
                .join(format!("{grandchild_id}.json")),
            &json!({
                "conversationId": grandchild_id,
                "subagentDescriptor": { "typeName": "self", "role": "Leaf Worker" },
                "state": "SUBAGENT_STATE_ALIVE"
            }),
        );

        let mut bridge =
            AntigravitySubagentBridge::new(app_data.clone(), root_id.to_owned(), HashSet::new());
        let first = bridge.poll();
        assert!(first.disk_progress);
        assert!(first.has_alive_subagents);
        assert_eq!(first.active_children.len(), 2);

        // Verify ACP v2 object format for subagent_update.state
        assert!(first.updates.iter().any(|(src, u)| {
            src == root_id
                && u["sessionUpdate"] == "subagent_update"
                && u["sessionId"] == child_id
                && u["title"] == "Codebase Investigator"
                && u["state"] == json!({ "state": "running" })
        }));
        assert!(first.updates.iter().any(|(src, u)| {
            src == root_id
                && u["sessionUpdate"] == "tool_call_content_chunk"
                && u["toolCallId"] == "call_invoke_1"
                && u["content"]["type"] == "session"
                && u["content"]["sessionId"] == child_id
        }));

        // Verify decoded args, toolSummary, locations, and stripped Created At / Completed At headers
        let tc1 = first
            .updates
            .iter()
            .find(|(src, u)| {
                src == child_id && u["sessionUpdate"] == "tool_call" && u["toolCallId"] == "tc_1"
            })
            .map(|(_, u)| u)
            .expect("tc_1 tool_call");
        assert_eq!(tc1["title"], "Read acp.rs");
        assert_eq!(tc1["rawInput"]["AbsolutePath"], "/repo/acp.rs");
        assert_eq!(tc1["locations"], json!([{ "path": "/repo/acp.rs" }]));

        let tc1_done = first
            .updates
            .iter()
            .find(|(src, u)| {
                src == child_id
                    && u["sessionUpdate"] == "tool_call_update"
                    && u["toolCallId"] == "tc_1"
            })
            .map(|(_, u)| u)
            .expect("tc_1 tool_call_update");
        assert_eq!(tc1_done["status"], "completed");
        assert_eq!(
            tc1_done["content"][0]["content"]["text"],
            "file contents here"
        );

        // Verify mcp_agena_* is suppressed and normalized MCP hint stripped `agena.` prefix
        assert!(
            !first
                .updates
                .iter()
                .any(|(src, u)| src == child_id && u["toolCallId"] == "tc_2")
        );
        let child_info = first
            .active_children
            .iter()
            .find(|c| c.native_id == child_id)
            .unwrap();
        assert_eq!(
            child_info.recent_mcp_hints,
            vec![AntigravityMcpHint {
                seq: 1,
                mcp_function: "tools_call".to_owned(),
                target_tool: Some("fs.read".to_owned()),
            }]
        );

        // 3. Subsequent poll with no changes produces zero updates
        let second = bridge.poll();
        assert!(second.updates.is_empty());
        assert!(!second.disk_progress);
        assert!(second.has_alive_subagents);

        // 4. Child finishes and writes final reply in same poll: final reply MUST precede terminal subagent_update
        write_json(
            &app_data
                .join("brain")
                .join(root_id)
                .join(".system_generated/subagents")
                .join(format!("{child_id}.json")),
            &json!({
                "conversationId": child_id,
                "subagentDescriptor": { "typeName": "self", "role": "Codebase Investigator" },
                "state": "SUBAGENT_STATE_KILLED"
            }),
        );
        append_jsonl(
            &child_transcript,
            &[
                json!({"step_index": 5, "type": "PLANNER_RESPONSE", "content": "Investigation complete."}),
            ],
        );

        let third = bridge.poll();
        assert!(third.disk_progress);
        let msg_idx = third
            .updates
            .iter()
            .position(|(src, u)| {
                src == child_id
                    && u["sessionUpdate"] == "agent_message"
                    && u["messageId"] == "step:5:message"
                    && u["content"][0]["text"] == "Investigation complete."
            })
            .expect("final agent_message");
        let term_idx = third
            .updates
            .iter()
            .position(|(src, u)| {
                src == root_id
                    && u["sessionUpdate"] == "subagent_update"
                    && u["sessionId"] == child_id
                    && u["state"] == json!({ "state": "completed", "stopReason": "end_turn" })
            })
            .expect("terminal subagent_update");
        assert!(
            msg_idx < term_idx,
            "final transcript message must be emitted before terminal subagent_update"
        );

        // 5. settle_alive_as_idle emits ACP v2 completed state object
        let settled = bridge.settle_alive_as_idle();
        assert!(settled.iter().any(|(src, u)| {
            src == child_id
                && u["sessionUpdate"] == "subagent_update"
                && u["sessionId"] == grandchild_id
                && u["state"] == json!({ "state": "completed", "stopReason": "end_turn" })
        }));
    }

    #[test]
    fn inbox_matching_ignores_read_json_undelivered_run_command_and_sorts_by_timestamp() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("antigravity-cli");
        let root_id = "root-inbox";
        let child_id = "child-inbox";

        write_json(
            &app_data
                .join("brain")
                .join(root_id)
                .join(".system_generated/subagents")
                .join(format!("{child_id}.json")),
            &json!({
                "conversationId": child_id,
                "subagentDescriptor": { "role": "Inbox Tester" },
                "state": "SUBAGENT_STATE_ALIVE"
            }),
        );

        let inbox = app_data
            .join("brain")
            .join(child_id)
            .join(".system_generated/messages");
        // read.json should be ignored as a message
        write_json(&inbox.join("read.json"), &json!({ "zzzz-early": true }));
        // undelivered/ subdir should be ignored
        write_json(
            &inbox.join("undelivered/000.json"),
            &json!({
                "sender": root_id,
                "recipient": child_id,
                "timestamp": "2026-12-14T09:00:00Z",
                "content": "Undelivered prompt",
                "sourceMetadata": { "tool": { "toolCall": { "id": "call_undelivered", "name": "invoke_subagent" } } }
            }),
        );
        // run_command notification with earlier UUID name should be filtered out
        write_json(
            &inbox.join("0000-run-cmd.json"),
            &json!({
                "sender": root_id,
                "recipient": child_id,
                "timestamp": "2026-12-14T09:30:00Z",
                "content": "Command completed",
                "sourceMetadata": { "tool": { "toolCall": { "id": "call_run_cmd", "name": "run_command" } } }
            }),
        );
        // Message with wrong recipient (sender matches, recipient does not) must be ignored
        write_json(
            &inbox.join("0001-other-recipient.json"),
            &json!({
                "sender": root_id,
                "recipient": "other-child",
                "timestamp": "2026-12-14T09:40:00Z",
                "content": "Wrong recipient prompt",
                "sourceMetadata": { "tool": { "toolCall": { "id": "call_other", "name": "invoke_subagent" } } }
            }),
        );
        // Later message with lexicographically smaller UUID
        write_json(
            &inbox.join("aaaa-later.json"),
            &json!({
                "sender": root_id,
                "recipient": child_id,
                "timestamp": "2026-12-14T10:05:00Z",
                "content": "Follow-up prompt",
                "sourceMetadata": { "tool": { "toolCall": { "id": "call_late", "name": "invoke_subagent" } } }
            }),
        );
        // Earlier launch message with lexicographically larger UUID
        write_json(
            &inbox.join("zzzz-early.json"),
            &json!({
                "sender": root_id,
                "recipient": child_id,
                "timestamp": "2026-12-14T10:00:00Z",
                "content": "True initial prompt",
                "sourceMetadata": { "tool": { "toolCall": { "id": "call_early", "name": "invoke_subagent" } } }
            }),
        );

        let mut bridge =
            AntigravitySubagentBridge::new(app_data, root_id.to_owned(), HashSet::new());
        let outcome = bridge.poll();
        assert!(outcome.updates.iter().any(|(src, u)| {
            src == root_id
                && u["sessionUpdate"] == "tool_call_content_chunk"
                && u["toolCallId"] == "call_early"
                && u["content"]["sessionId"] == child_id
        }));
        assert!(outcome.updates.iter().any(|(src, u)| {
            src == child_id
                && u["sessionUpdate"] == "session_message"
                && u["messageId"] == format!("init:{child_id}")
                && u["content"][0]["text"] == "True initial prompt"
        }));
    }

    #[test]
    fn resolves_true_ended_state_from_parent_inbox_and_avoids_resurrecting_on_reopen() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("antigravity-cli");
        let root_id = "root-alive-check";
        let done_child = "child-reported";
        let stopped_child = "child-stopped";
        let active_child = "child-active";

        for (cid, role) in [
            (done_child, "Reported Worker"),
            (stopped_child, "Stopped Worker"),
            (active_child, "Active Worker"),
        ] {
            // Real agy leaves all three as SUBAGENT_STATE_ALIVE on disk
            write_json(
                &app_data
                    .join("brain")
                    .join(root_id)
                    .join(".system_generated/subagents")
                    .join(format!("{cid}.json")),
                &json!({
                    "conversationId": cid,
                    "subagentDescriptor": { "role": role },
                    "state": "SUBAGENT_STATE_ALIVE"
                }),
            );
        }

        // done_child sent its completion report to parent inbox (and parent read it)
        let parent_inbox = app_data
            .join("brain")
            .join(root_id)
            .join(".system_generated/messages");
        write_json(
            &parent_inbox.join("msg-done.json"),
            &json!({
                "id": "msg-done",
                "sender": done_child,
                "recipient": root_id,
                "timestamp": "2026-12-14T10:02:00Z",
                "content": "All done."
            }),
        );
        // Global stop notice at 10:05:00Z
        write_json(
            &parent_inbox.join("msg-stop.json"),
            &json!({
                "id": "msg-stop",
                "sender": "system",
                "timestamp": "2026-12-14T10:05:00Z",
                "content": "[Notice] All subagents were stopped due to user force cancellation."
            }),
        );
        write_json(
            &parent_inbox.join("read.json"),
            &json!({ "msg-done": true, "msg-stop": true }),
        );

        // stopped_child's last transcript step predates the stop notice
        append_jsonl(
            &app_data
                .join("brain")
                .join(stopped_child)
                .join(".system_generated/logs/transcript.jsonl"),
            &[json!({
                "step_index": 0,
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-12-14T10:01:00Z",
                "content": "Working before stop..."
            })],
        );
        // active_child was woken AFTER the stop notice
        write_json(
            &app_data
                .join("brain")
                .join(active_child)
                .join(".system_generated/messages/wake.json"),
            &json!({
                "id": "wake-1",
                "sender": root_id,
                "recipient": active_child,
                "priority": "MESSAGE_PRIORITY_HIGH",
                "timestamp": "2026-12-14T10:06:00Z",
                "content": "Continue work",
                "sourceMetadata": { "tool": { "toolCall": { "id": "call_active", "name": "invoke_subagent" } } }
            }),
        );

        // Cold reopen with done_child and stopped_child already mirrored
        let mut bridge = AntigravitySubagentBridge::new(
            app_data.clone(),
            root_id.to_owned(),
            HashSet::from([done_child.to_owned(), stopped_child.to_owned()]),
        );
        let outcome = bridge.poll();

        // Only active_child is alive
        assert!(outcome.has_alive_subagents);
        let alive_ids: Vec<&str> = outcome
            .active_children
            .iter()
            .filter(|c| c.alive)
            .map(|c| c.native_id.as_str())
            .collect();
        assert_eq!(alive_ids, vec![active_child]);

        // Already-mirrored historical children must NOT be resurrected or replayed
        assert!(!outcome.updates.iter().any(|(src, u)| {
            src == done_child
                || src == stopped_child
                || (u["sessionUpdate"] == "subagent_update"
                    && (u["sessionId"] == done_child || u["sessionId"] == stopped_child))
        }));

        // If parent sends a follow-up message to done_child after its report, it wakes back up
        write_json(
            &app_data
                .join("brain")
                .join(done_child)
                .join(".system_generated/messages/followup.json"),
            &json!({
                "id": "followup-1",
                "sender": root_id,
                "recipient": done_child,
                "priority": "MESSAGE_PRIORITY_HIGH",
                "timestamp": "2026-12-14T10:07:00Z",
                "content": "Please check one more file."
            }),
        );
        let wake_poll = bridge.poll();
        assert!(wake_poll.updates.iter().any(|(src, u)| {
            src == root_id
                && u["sessionUpdate"] == "subagent_update"
                && u["sessionId"] == done_child
                && u["state"] == json!({ "state": "running" })
        }));
    }

    #[test]
    fn pending_tools_cleared_at_boundaries_running_tool_in_progress_error_extracted_and_background_tracked()
     {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("antigravity-cli");
        let root_id = "root-tools";
        let child_id = "child-tools";

        write_json(
            &app_data
                .join("brain")
                .join(root_id)
                .join(".system_generated/subagents")
                .join(format!("{child_id}.json")),
            &json!({
                "conversationId": child_id,
                "subagentDescriptor": { "role": "Tool Worker" },
                "state": "SUBAGENT_STATE_ALIVE"
            }),
        );

        let transcript = app_data
            .join("brain")
            .join(child_id)
            .join(".system_generated/logs/transcript.jsonl");
        append_jsonl(
            &transcript,
            &[
                // Turn 1: tool call with NO result before next PLANNER_RESPONSE -> must be cleared
                json!({
                    "step_index": 1,
                    "type": "PLANNER_RESPONSE",
                    "tool_calls": [
                        { "id": "stale_tc", "name": "view_file", "args": { "Path": "\"/a.rs\"" } }
                    ]
                }),
                // Turn 2: edit tool (diff + locations) + background run_command + failing tool
                json!({
                    "step_index": 2,
                    "type": "PLANNER_RESPONSE",
                    "tool_calls": [
                        {
                            "id": "edit_tc",
                            "name": "replace_file_content",
                            "args": {
                                "TargetFile": "\"/repo/lib.rs\"",
                                "TargetContent": "\"old()\"",
                                "ReplacementContent": "\"new()\""
                            }
                        },
                        {
                            "id": "bg_tc",
                            "name": "run_command",
                            "args": { "CommandLine": "\"cargo test\"" }
                        },
                        {
                            "id": "err_tc",
                            "name": "view_file",
                            "args": { "Path": "\"/missing.rs\"" }
                        }
                    ]
                }),
                json!({ "step_index": 3, "type": "GENERIC", "status": "DONE", "content": "ok" }),
                json!({
                    "step_index": 4,
                    "type": "GENERIC",
                    "status": "RUNNING",
                    "content": "Tool is running as a background task with task id: bg_42"
                }),
                json!({
                    "step_index": 5,
                    "type": "GENERIC",
                    "status": "ERROR",
                    "error": "ENOENT: /missing.rs"
                }),
                // Inter-agent SYSTEM_MESSAGE wake + USER_INPUT + ERROR_MESSAGE + background finish
                json!({
                    "step_index": 6,
                    "type": "SYSTEM_MESSAGE",
                    "content": "<SYSTEM_MESSAGE>\n[Message] sender=root-tools content=Please wrap up\n</SYSTEM_MESSAGE>"
                }),
                json!({
                    "step_index": 7,
                    "type": "USER_INPUT",
                    "content": "Direct user follow-up"
                }),
                json!({
                    "step_index": 8,
                    "type": "SYSTEM_MESSAGE",
                    "content": "[Message] sender=bg_42 content=Task id \"bg_42\" finished with result: all passed"
                }),
                json!({
                    "step_index": 9,
                    "type": "ERROR_MESSAGE",
                    "error": "rate limit reached"
                }),
            ],
        );

        let mut bridge =
            AntigravitySubagentBridge::new(app_data, root_id.to_owned(), HashSet::new());
        let outcome = bridge.poll();

        // stale_tc must NOT receive edit_tc's DONE result
        assert!(!outcome.updates.iter().any(|(src, u)| {
            src == child_id
                && u["sessionUpdate"] == "tool_call_update"
                && u["toolCallId"] == "stale_tc"
        }));

        // edit_tc gets diff + locations and DONE result
        let edit_call = outcome
            .updates
            .iter()
            .find(|(src, u)| {
                src == child_id && u["sessionUpdate"] == "tool_call" && u["toolCallId"] == "edit_tc"
            })
            .map(|(_, u)| u)
            .expect("edit_tc");
        assert_eq!(edit_call["locations"], json!([{ "path": "/repo/lib.rs" }]));
        assert_eq!(edit_call["content"][0]["type"], "diff");
        assert_eq!(edit_call["content"][0]["oldText"], "old()");
        assert_eq!(edit_call["content"][0]["newText"], "new()");

        // bg_tc first maps RUNNING -> in_progress, then completes on background finish notice
        let bg_updates: Vec<&str> = outcome
            .updates
            .iter()
            .filter(|(src, u)| {
                src == child_id
                    && u["sessionUpdate"] == "tool_call_update"
                    && u["toolCallId"] == "bg_tc"
            })
            .filter_map(|(_, u)| u["status"].as_str())
            .collect();
        assert_eq!(bg_updates, vec!["in_progress", "completed"]);

        // err_tc extracts entry["error"]
        let err_update = outcome
            .updates
            .iter()
            .find(|(src, u)| {
                src == child_id
                    && u["sessionUpdate"] == "tool_call_update"
                    && u["toolCallId"] == "err_tc"
            })
            .map(|(_, u)| u)
            .expect("err_tc update");
        assert_eq!(err_update["status"], "failed");
        assert_eq!(
            err_update["content"][0]["content"]["text"],
            "ENOENT: /missing.rs"
        );

        // SYSTEM_MESSAGE wake, USER_INPUT, and ERROR_MESSAGE are emitted
        assert!(outcome.updates.iter().any(|(src, u)| {
            src == child_id
                && u["sessionUpdate"] == "user_message"
                && u["messageId"] == "step:6:user"
                && u["content"][0]["text"] == "Please wrap up"
        }));
        assert!(outcome.updates.iter().any(|(src, u)| {
            src == child_id
                && u["sessionUpdate"] == "user_message"
                && u["messageId"] == "step:7:user"
                && u["content"][0]["text"] == "Direct user follow-up"
        }));
        assert!(outcome.updates.iter().any(|(src, u)| {
            src == child_id
                && u["sessionUpdate"] == "notice"
                && u["severity"] == "error"
                && u["description"] == "rate limit reached"
        }));
    }

    #[test]
    fn discovers_swarm_members_and_blocks_symlinks() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("antigravity-cli");
        let root_id = "root-swarm";
        let worker_active = "swarm-worker-1";
        let worker_parked = "swarm-worker-2";

        write_json(
            &app_data
                .join("brain")
                .join(root_id)
                .join(".system_generated/swarm/members.json"),
            &json!({
                "members": {
                    "lead": {
                        "conversation_id": root_id,
                        "role": "coordinator",
                        "wake_mode": "working"
                    },
                    "alice": {
                        "conversation_id": worker_active,
                        "role": "worker",
                        "wake_mode": "working",
                        "desired_state": "RUNNING",
                        "phase": "RUNNING"
                    },
                    "bob": {
                        "conversation_id": worker_parked,
                        "role": "worker",
                        "wake_mode": "mentions",
                        "desired_state": "RUNNING"
                    }
                }
            }),
        );
        write_json(
            &app_data
                .join("brain")
                .join(worker_active)
                .join(".system_generated/messages/001.json"),
            &json!({
                "sender": root_id,
                "recipient": worker_active,
                "timestamp": "2026-12-14T11:00:00Z",
                "content": "Audit module A",
                "sourceMetadata": {
                    "tool": {
                        "conversationId": root_id,
                        "toolCall": { "id": "call_swarm_1", "name": "swarm" }
                    }
                }
            }),
        );

        // Create a symlinked subagent json pointing outside brain_root -> must be ignored
        #[cfg(unix)]
        {
            let outside = dir.path().join("secret.json");
            write_json(
                &outside,
                &json!({
                    "conversationId": "escaped-child",
                    "subagentDescriptor": { "role": "Escaped" },
                    "state": "SUBAGENT_STATE_ALIVE"
                }),
            );
            let subagents_dir = app_data
                .join("brain")
                .join(root_id)
                .join(".system_generated/subagents");
            std::fs::create_dir_all(&subagents_dir).unwrap();
            std::os::unix::fs::symlink(&outside, subagents_dir.join("escaped-child.json")).unwrap();
        }

        let mut bridge =
            AntigravitySubagentBridge::new(app_data, root_id.to_owned(), HashSet::new());
        let outcome = bridge.poll();

        assert!(outcome.has_alive_subagents);
        assert!(outcome.updates.iter().any(|(src, u)| {
            src == root_id
                && u["sessionUpdate"] == "subagent_update"
                && u["sessionId"] == worker_active
                && u["title"] == "@alice"
                && u["state"] == json!({ "state": "running" })
        }));
        assert!(outcome.updates.iter().any(|(src, u)| {
            src == root_id
                && u["sessionUpdate"] == "subagent_update"
                && u["sessionId"] == worker_parked
                && u["title"] == "@bob"
                && u["state"] == json!({ "state": "completed", "stopReason": "end_turn" })
        }));
        assert!(outcome.updates.iter().any(|(src, u)| {
            src == root_id
                && u["sessionUpdate"] == "tool_call_content_chunk"
                && u["toolCallId"] == "call_swarm_1"
                && u["content"]["sessionId"] == worker_active
        }));
        assert!(
            !outcome
                .active_children
                .iter()
                .any(|c| c.native_id == "escaped-child")
        );
    }

    #[test]
    fn bridged_text_messages_apply_cleanly_to_external_agent_state() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("antigravity-cli");
        let root_id = "root-state-e2e";
        let child_id = "child-state-e2e";

        write_json(
            &app_data
                .join("brain")
                .join(root_id)
                .join(".system_generated/subagents")
                .join(format!("{child_id}.json")),
            &json!({
                "conversationId": child_id,
                "subagentDescriptor": { "role": "State Verifier" },
                "state": "SUBAGENT_STATE_ALIVE"
            }),
        );
        write_json(
            &app_data
                .join("brain")
                .join(child_id)
                .join(".system_generated/messages/001.json"),
            &json!({
                "sender": root_id,
                "recipient": child_id,
                "timestamp": "2026-12-14T12:00:00Z",
                "content": "Initial task prompt",
                "sourceMetadata": {
                    "tool": {
                        "conversationId": root_id,
                        "toolCall": { "id": "call_init", "name": "invoke_subagent" }
                    }
                }
            }),
        );
        append_jsonl(
            &app_data
                .join("brain")
                .join(child_id)
                .join(".system_generated/logs/transcript.jsonl"),
            &[
                json!({
                    "step_index": 1,
                    "type": "PLANNER_RESPONSE",
                    "thinking": "First thought",
                    "content": "First reply"
                }),
                json!({
                    "step_index": 2,
                    "type": "PLANNER_RESPONSE",
                    "thinking": "Second thought",
                    "content": "Second reply"
                }),
            ],
        );

        let mut bridge =
            AntigravitySubagentBridge::new(app_data, root_id.to_owned(), HashSet::new());
        let outcome = bridge.poll();

        let mut state = agena_storage::kernel::ExternalAgentState::default();
        let mut text_updates_applied = 0usize;
        for (source, update) in &outcome.updates {
            let kind = update["sessionUpdate"].as_str().unwrap_or_default();
            let changed = crate::session::manager::external_agent::state::apply_native_update(
                &mut state, root_id, source, update,
            );
            if matches!(
                kind,
                "session_message" | "agent_thought" | "agent_message" | "user_message"
            ) {
                assert!(
                    changed,
                    "state::apply_native_update dropped {kind}: {update}"
                );
                text_updates_applied += 1;
            }
        }
        assert_eq!(text_updates_applied, 5);

        let child = state
            .details
            .subagents
            .get(child_id)
            .expect("child registered in state");
        let summary: Vec<(&str, &str, &str)> = child
            .messages
            .iter()
            .map(|m| (m.id.as_str(), m.role.as_str(), m.text.as_str()))
            .collect();
        assert_eq!(
            summary,
            vec![
                (
                    "init:child-state-e2e",
                    "inter_session",
                    "Initial task prompt"
                ),
                ("step:1:thought", "reasoning", "First thought"),
                ("step:1:message", "assistant", "First reply"),
                ("step:2:thought", "reasoning", "Second thought"),
                ("step:2:message", "assistant", "Second reply"),
            ]
        );
    }

    #[test]
    fn transient_error_is_cleared_by_planner_recovery_and_send_message_wake() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("antigravity-cli");
        let root_id = "root-transient-err";
        let child_id = "child-transient-err";

        write_json(
            &app_data
                .join("brain")
                .join(root_id)
                .join(".system_generated/subagents")
                .join(format!("{child_id}.json")),
            &json!({
                "conversationId": child_id,
                "subagentDescriptor": { "role": "Resilient Worker" },
                "state": "SUBAGENT_STATE_ALIVE"
            }),
        );
        let transcript = app_data
            .join("brain")
            .join(child_id)
            .join(".system_generated/logs/transcript.jsonl");
        let parent_inbox = app_data
            .join("brain")
            .join(root_id)
            .join(".system_generated/messages");

        // Poll 1: child hits a transient ERROR_MESSAGE while still running.
        append_jsonl(
            &transcript,
            &[json!({
                "step_index": 1,
                "type": "ERROR_MESSAGE",
                "created_at": "2026-12-14T13:00:00Z",
                "error": "temporary rate limit"
            })],
        );
        let mut bridge =
            AntigravitySubagentBridge::new(app_data.clone(), root_id.to_owned(), HashSet::new());
        let poll1 = bridge.poll();
        assert!(poll1.has_alive_subagents);

        // Poll 2: child recovers with a non-error PLANNER_RESPONSE and reports completion.
        append_jsonl(
            &transcript,
            &[json!({
                "step_index": 2,
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-12-14T13:00:05Z",
                "content": "Recovered and finished."
            })],
        );
        write_json(
            &parent_inbox.join("report-1.json"),
            &json!({
                "id": "report-1",
                "sender": child_id,
                "recipient": root_id,
                "timestamp": "2026-12-14T13:00:06Z",
                "content": "Done"
            }),
        );
        let poll2 = bridge.poll();
        assert!(poll2.updates.iter().any(|(src, u)| {
            src == root_id
                && u["sessionUpdate"] == "subagent_update"
                && u["sessionId"] == child_id
                && u["state"] == json!({ "state": "completed", "stopReason": "end_turn" })
        }));

        // Poll 3: child is woken, fails with ERROR_MESSAGE and reports -> failed.
        write_json(
            &app_data
                .join("brain")
                .join(child_id)
                .join(".system_generated/messages/wake-1.json"),
            &json!({
                "id": "wake-1",
                "sender": root_id,
                "recipient": child_id,
                "priority": "MESSAGE_PRIORITY_HIGH",
                "timestamp": "2026-12-14T13:01:00Z",
                "content": "Second task"
            }),
        );
        let _ = bridge.poll();
        append_jsonl(
            &transcript,
            &[json!({
                "step_index": 3,
                "type": "ERROR_MESSAGE",
                "created_at": "2026-12-14T13:01:05Z",
                "error": "hard failure"
            })],
        );
        write_json(
            &parent_inbox.join("report-2.json"),
            &json!({
                "id": "report-2",
                "sender": child_id,
                "recipient": root_id,
                "timestamp": "2026-12-14T13:01:06Z",
                "content": "Failed"
            }),
        );
        write_json(
            &app_data
                .join("brain")
                .join(child_id)
                .join(".system_generated/messages/read.json"),
            &json!({ "wake-1": true }),
        );
        let poll_failed = bridge.poll();
        assert!(poll_failed.updates.iter().any(|(src, u)| {
            src == root_id
                && u["sessionUpdate"] == "subagent_update"
                && u["sessionId"] == child_id
                && u["state"]["state"] == "failed"
        }));

        // Poll 4: send_message wakes child again -> clears last_error_message -> completes cleanly.
        write_json(
            &app_data
                .join("brain")
                .join(child_id)
                .join(".system_generated/messages/wake-2.json"),
            &json!({
                "id": "wake-2",
                "sender": root_id,
                "recipient": child_id,
                "priority": "MESSAGE_PRIORITY_HIGH",
                "timestamp": "2026-12-14T13:02:00Z",
                "content": "Retry task"
            }),
        );
        let _ = bridge.poll();
        write_json(
            &app_data
                .join("brain")
                .join(child_id)
                .join(".system_generated/messages/read.json"),
            &json!({ "wake-1": true, "wake-2": true }),
        );
        write_json(
            &parent_inbox.join("report-3.json"),
            &json!({
                "id": "report-3",
                "sender": child_id,
                "recipient": root_id,
                "timestamp": "2026-12-14T13:02:05Z",
                "content": "Succeeded on retry"
            }),
        );
        let poll_recovered = bridge.poll();
        assert!(poll_recovered.updates.iter().any(|(src, u)| {
            src == root_id
                && u["sessionUpdate"] == "subagent_update"
                && u["sessionId"] == child_id
                && u["state"] == json!({ "state": "completed", "stopReason": "end_turn" })
        }));
    }

    #[test]
    fn stop_notice_with_source_conversation_id_cancels_child_without_polluting_reported() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("antigravity-cli");
        let root_id = "root-stop-src";
        let child_id = "child-stop-src";

        write_json(
            &app_data
                .join("brain")
                .join(root_id)
                .join(".system_generated/subagents")
                .join(format!("{child_id}.json")),
            &json!({
                "conversationId": child_id,
                "subagentDescriptor": { "role": "Cancelled Worker" },
                "state": "SUBAGENT_STATE_ALIVE"
            }),
        );
        append_jsonl(
            &app_data
                .join("brain")
                .join(child_id)
                .join(".system_generated/logs/transcript.jsonl"),
            &[json!({
                "step_index": 0,
                "type": "PLANNER_RESPONSE",
                "created_at": "2026-12-14T14:00:00Z",
                "content": "Working..."
            })],
        );
        write_json(
            &app_data
                .join("brain")
                .join(root_id)
                .join(".system_generated/messages/stop.json"),
            &json!({
                "id": "stop-1",
                "sender": "system",
                "timestamp": "2026-12-14T14:05:00Z",
                "content": "[Notice] Subagent stopped due to user force cancellation.",
                "sourceMetadata": {
                    "conversationId": child_id
                }
            }),
        );

        let mut bridge =
            AntigravitySubagentBridge::new(app_data, root_id.to_owned(), HashSet::new());
        let summary = bridge.read_parent_inbox_summary(root_id);
        assert!(summary.stopped_at_ms.is_some());
        assert!(
            !summary.reported.contains_key(child_id),
            "stop notice must not pollute summary.reported"
        );

        let outcome = bridge.poll();
        assert!(outcome.updates.iter().any(|(src, u)| {
            src == root_id
                && u["sessionUpdate"] == "subagent_update"
                && u["sessionId"] == child_id
                && u["state"] == json!({ "state": "cancelled", "stopReason": "cancelled" })
        }));
    }

    #[test]
    fn invalid_tool_result_status_maps_to_failed_and_mcp_hints_have_monotonic_seq() {
        assert_eq!(map_tool_result_status("INVALID"), "failed");

        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().join("antigravity-cli");
        let root_id = "root-seq-invalid";
        let child_id = "child-seq-invalid";

        write_json(
            &app_data
                .join("brain")
                .join(root_id)
                .join(".system_generated/subagents")
                .join(format!("{child_id}.json")),
            &json!({
                "conversationId": child_id,
                "subagentDescriptor": { "role": "Loop Worker" },
                "state": "SUBAGENT_STATE_ALIVE"
            }),
        );
        let mut entries = Vec::new();
        for i in 1..=20u64 {
            entries.push(json!({
                "step_index": i * 2,
                "type": "PLANNER_RESPONSE",
                "tool_calls": [{
                    "id": format!("mcp_{i}"),
                    "name": "mcp_agena_tools_call",
                    "args": { "tool": "\"fs.read\"" }
                }]
            }));
            entries.push(json!({
                "step_index": i * 2 + 1,
                "type": "GENERIC",
                "status": "DONE",
                "content": "ok"
            }));
        }
        entries.push(json!({
            "step_index": 100,
            "type": "PLANNER_RESPONSE",
            "tool_calls": [{
                "id": "bad_tc",
                "name": "view_file",
                "args": { "Path": "\"/bad\"" }
            }]
        }));
        entries.push(json!({
            "step_index": 101,
            "type": "GENERIC",
            "status": "INVALID",
            "error": "invalid arguments"
        }));
        append_jsonl(
            &app_data
                .join("brain")
                .join(child_id)
                .join(".system_generated/logs/transcript.jsonl"),
            &entries,
        );

        let mut bridge =
            AntigravitySubagentBridge::new(app_data, root_id.to_owned(), HashSet::new());
        let outcome = bridge.poll();

        let child_info = outcome
            .active_children
            .iter()
            .find(|c| c.native_id == child_id)
            .unwrap();
        let seqs: Vec<u64> = child_info.recent_mcp_hints.iter().map(|h| h.seq).collect();
        assert_eq!(seqs, (5..=20).collect::<Vec<u64>>());

        let bad_update = outcome
            .updates
            .iter()
            .find(|(src, u)| {
                src == child_id
                    && u["sessionUpdate"] == "tool_call_update"
                    && u["toolCallId"] == "bad_tc"
            })
            .map(|(_, u)| u)
            .expect("bad_tc update");
        assert_eq!(bad_update["status"], "failed");
    }

    #[test]
    fn seed_existing_terminal_children_skips_historical_replay_but_mirrors_alive_and_revived() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().to_path_buf();
        let root_id = "11111111-1111-1111-1111-111111111111";
        let old_done = "22222222-2222-2222-2222-222222222222";
        let pre_alive = "33333333-3333-3333-3333-333333333333";
        let newly_spawned = "44444444-4444-4444-4444-444444444444";

        // Pre-existing completed subagent from native Antigravity history.
        write_json(
            &app_data
                .join("brain")
                .join(root_id)
                .join(".system_generated/subagents")
                .join(format!("{old_done}.json")),
            &json!({ "id": old_done, "title": "Old Done", "state": "SUBAGENT_STATE_COMPLETED" }),
        );
        append_jsonl(
            &app_data
                .join("brain")
                .join(old_done)
                .join(".system_generated/logs/transcript.jsonl"),
            &[json!({
                "type": "PLANNER_RESPONSE",
                "timestamp": "2026-04-01T10:00:00Z",
                "content": "historical message that must not be replayed"
            })],
        );

        // Pre-existing still-running subagent.
        write_json(
            &app_data
                .join("brain")
                .join(root_id)
                .join(".system_generated/subagents")
                .join(format!("{pre_alive}.json")),
            &json!({ "id": pre_alive, "title": "Pre Alive", "state": "SUBAGENT_STATE_ALIVE" }),
        );
        append_jsonl(
            &app_data
                .join("brain")
                .join(pre_alive)
                .join(".system_generated/logs/transcript.jsonl"),
            &[json!({
                "type": "PLANNER_RESPONSE",
                "timestamp": "2026-04-01T10:01:00Z",
                "content": "still working"
            })],
        );

        let mut bridge =
            AntigravitySubagentBridge::new(app_data.clone(), root_id.to_owned(), HashSet::new());
        bridge.seed_existing_terminal_children();

        let first = bridge.poll();
        assert!(
            !first.updates.iter().any(|(src, _)| src == old_done),
            "pre-existing terminal child must not replay historical updates: {:?}",
            first.updates
        );
        assert!(
            first
                .updates
                .iter()
                .any(|(src, u)| { src == pre_alive && u["sessionUpdate"] == "agent_message" }),
            "pre-existing alive child must still be mirrored"
        );

        // Newly spawned child (even if already completed before poll) must be mirrored.
        write_json(
            &app_data
                .join("brain")
                .join(root_id)
                .join(".system_generated/subagents")
                .join(format!("{newly_spawned}.json")),
            &json!({ "id": newly_spawned, "title": "New Child", "state": "SUBAGENT_STATE_COMPLETED" }),
        );
        append_jsonl(
            &app_data
                .join("brain")
                .join(newly_spawned)
                .join(".system_generated/logs/transcript.jsonl"),
            &[json!({
                "type": "PLANNER_RESPONSE",
                "timestamp": "2026-04-01T10:02:00Z",
                "content": "brand new work"
            })],
        );

        // Reviving the seeded historical child mirrors only newly appended lines.
        write_json(
            &app_data
                .join("brain")
                .join(root_id)
                .join(".system_generated/subagents")
                .join(format!("{old_done}.json")),
            &json!({ "id": old_done, "title": "Old Done", "state": "SUBAGENT_STATE_ALIVE" }),
        );
        append_jsonl(
            &app_data
                .join("brain")
                .join(old_done)
                .join(".system_generated/logs/transcript.jsonl"),
            &[json!({
                "type": "PLANNER_RESPONSE",
                "timestamp": "2026-04-01T10:03:00Z",
                "content": "revived turn message"
            })],
        );

        let second = bridge.poll();
        assert!(
            second.updates.iter().any(|(src, u)| {
                src == newly_spawned
                    && u["sessionUpdate"] == "agent_message"
                    && u["content"][0]["text"] == "brand new work"
            }),
            "newly spawned child must be mirrored"
        );
        let old_messages: Vec<&str> = second
            .updates
            .iter()
            .filter(|(src, u)| src == old_done && u["sessionUpdate"] == "agent_message")
            .filter_map(|(_, u)| u["content"][0]["text"].as_str())
            .collect();
        assert_eq!(old_messages, vec!["revived turn message"]);
    }

    #[test]
    fn child_transcript_recognizes_call_mcp_tool_wrapper_for_agena() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().to_path_buf();
        let root_id = "11111111-1111-1111-1111-111111111111";
        let child_id = "55555555-5555-5555-5555-555555555555";

        write_json(
            &app_data
                .join("brain")
                .join(root_id)
                .join(".system_generated/subagents")
                .join(format!("{child_id}.json")),
            &json!({ "id": child_id, "title": "MCP Child", "state": "SUBAGENT_STATE_ALIVE" }),
        );
        append_jsonl(
            &app_data
                .join("brain")
                .join(child_id)
                .join(".system_generated/logs/transcript.jsonl"),
            &[json!({
                "type": "PLANNER_RESPONSE",
                "timestamp": "2026-04-01T10:00:00Z",
                "tool_calls": [
                    {
                        "id": "tc-agena",
                        "name": "call_mcp_tool",
                        "args": {
                            "ServerName": "agena",
                            "ToolName": "tools_call",
                            "Arguments": { "tool": "agena.shell.exec", "input": { "command": "ls" } }
                        }
                    },
                    {
                        "id": "tc-other",
                        "name": "call_mcp_tool",
                        "args": {
                            "ServerName": "github",
                            "ToolName": "tools_call",
                            "Arguments": {}
                        }
                    }
                ]
            })],
        );

        let mut bridge =
            AntigravitySubagentBridge::new(app_data, root_id.to_owned(), HashSet::new());
        let outcome = bridge.poll();

        assert!(
            !outcome
                .updates
                .iter()
                .any(|(src, u)| { src == child_id && u["toolCallId"] == "tc-agena" }),
            "Agena call_mcp_tool wrapper must be suppressed from visible child tool cards"
        );
        assert!(
            outcome.updates.iter().any(|(src, u)| {
                src == child_id
                    && u["sessionUpdate"] == "tool_call"
                    && u["toolCallId"] == "tc-other"
            }),
            "third-party call_mcp_tool must still be emitted as a normal child tool call"
        );
        let child_info = outcome
            .active_children
            .iter()
            .find(|c| c.native_id == child_id)
            .unwrap();
        assert_eq!(child_info.recent_mcp_hints.len(), 1);
        assert_eq!(child_info.recent_mcp_hints[0].mcp_function, "tools_call");
        assert_eq!(
            child_info.recent_mcp_hints[0].target_tool.as_deref(),
            Some("shell.exec")
        );
    }

    #[test]
    fn out_of_order_tool_results_match_by_id_and_oversized_line_does_not_wedge_tail() {
        let dir = tempfile::tempdir().unwrap();
        let app_data = dir.path().to_path_buf();
        let root_id = "11111111-1111-1111-1111-111111111111";
        let child_id = "66666666-6666-6666-6666-666666666666";

        write_json(
            &app_data
                .join("brain")
                .join(root_id)
                .join(".system_generated/subagents")
                .join(format!("{child_id}.json")),
            &json!({ "id": child_id, "title": "Parallel Child", "state": "SUBAGENT_STATE_ALIVE" }),
        );
        let transcript_path = app_data
            .join("brain")
            .join(child_id)
            .join(".system_generated/logs/transcript.jsonl");
        append_jsonl(
            &transcript_path,
            &[
                json!({
                    "type": "PLANNER_RESPONSE",
                    "timestamp": "2026-04-01T10:00:00Z",
                    "tool_calls": [
                        {
                            "id": "tc-agena-first",
                            "name": "call_mcp_tool",
                            "args": { "ServerName": "agena", "ToolName": "plugins_list", "Arguments": {} }
                        },
                        {
                            "id": "tc-visible-second",
                            "name": "read_file",
                            "args": { "path": "README.md" }
                        }
                    ]
                }),
                // Second tool finishes before the first one.
                json!({
                    "type": "GENERIC",
                    "tool_call_id": "tc-visible-second",
                    "status": "DONE",
                    "content": "readme contents"
                }),
                json!({
                    "type": "GENERIC",
                    "tool_call_id": "tc-agena-first",
                    "status": "DONE",
                    "content": "plugins json"
                }),
            ],
        );

        let mut bridge =
            AntigravitySubagentBridge::new(app_data, root_id.to_owned(), HashSet::new());
        let outcome = bridge.poll();

        assert!(
            outcome.updates.iter().any(|(src, u)| {
                src == child_id
                    && u["sessionUpdate"] == "tool_call_update"
                    && u["toolCallId"] == "tc-visible-second"
                    && u["status"] == "completed"
            }),
            "out-of-order visible tool result must still complete tc-visible-second"
        );
        assert!(
            !outcome
                .updates
                .iter()
                .any(|(src, u)| { src == child_id && u["toolCallId"] == "tc-agena-first" }),
            "suppressed Agena MCP tool result must remain hidden"
        );

        // Verify read_new_jsonl_lines skips a >4 MiB single line without wedging subsequent lines.
        let oversized_path = dir.path().join("oversized.jsonl");
        let mut f = std::fs::File::create(&oversized_path).unwrap();
        let big = "x".repeat(MAX_TRANSCRIPT_READ_BYTES + 1024);
        writeln!(f, r#"{{"blob":"{big}"}}"#).unwrap();
        writeln!(f, r#"{{"type":"PLANNER_RESPONSE","content":"after big"}}"#).unwrap();
        drop(f);

        let (offset_after_skip, first_lines) = read_new_jsonl_lines(&oversized_path, 0);
        assert!(first_lines.is_empty());
        assert!(offset_after_skip > MAX_TRANSCRIPT_READ_BYTES as u64);

        let (_, next_lines) = read_new_jsonl_lines(&oversized_path, offset_after_skip);
        assert_eq!(next_lines.len(), 1);
        assert!(next_lines[0].contains("after big"));
    }
}
