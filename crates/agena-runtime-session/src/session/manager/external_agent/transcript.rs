use std::collections::{BTreeMap, BTreeSet};

use super::*;
use crate::session::kernel::media::{MediaBinding, uri};
use crate::session::manager::{results::append_text_chunks, results_text::truncate};
use agena_domain::{
    AttachmentItem, AttachmentKind, AttachmentSource, DocumentMutation, ExternalAgentCompaction,
    ExternalAgentNotice, ExternalAgentOption, MAX_DOCUMENT_BYTES, RawOutput, StructuredObject,
    ToolInvocation, ViewBlock, text::truncate_utf8_prefix,
};
use agena_runtime_contracts::{
    NoticePart,
    part_content::{CompactionContent, compaction_notice_text},
};
use agena_runtime_tools::{media_input::PreparedMedia, tool::human_view::BuiltinHumanRenderer};
use agena_storage::kernel::{
    DocumentOutput, ExternalAgentContextUsage, ExternalAgentCursorEntity, ExternalAgentPlan,
};
use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

pub(super) mod message;
pub(super) mod subagents;
use message::{MessageTarget, MessageUpdate, NativeMessages};
use subagents::{ChildMcpToolTarget, ChildMirrors};

const TITLE_BYTES: usize = 512;
const TOOL_OUTPUT_BYTES: usize = 32 * 1024;
pub(super) const TOOL_DIFF_BYTES: usize = 96 * 1024;
const MEDIA_BASE64_BYTES: usize = 8 * 1024 * 1024;
const MAX_CONTENT_ITEMS: usize = 32;

#[derive(Default)]
pub(super) struct Transcript {
    output: Option<(bool, TextOutput)>,
    messages: NativeMessages,
    link: Option<ExternalAgentLink>,
    state: ExternalAgentState,
    // Keep completed IDs until the turn ends so repeated updates cannot open
    // another row. The MCP callback records forwarded Agena tools separately.
    tools: BTreeMap<(String, String), Option<NativeTool>>,
    subagents: ChildMirrors,
    routed_command: Option<String>,
    pre_turn_context: Option<ExternalAgentContextUsage>,
    pre_turn_options: Vec<ExternalAgentOption>,
    pre_turn_plans: BTreeMap<String, ExternalAgentPlan>,
    emitted_visible_output: bool,
    observed_compactions: Vec<String>,
    emitted_compactions: BTreeSet<String>,
    observed_non_compacted_compaction: bool,
    turn_session_messages: Vec<String>,
    emitted_notices: BTreeSet<(String, String, Option<String>, Option<String>)>,
}

impl Transcript {
    pub(super) async fn start_native_session(
        &mut self,
        turn: &ExternalTurn,
        link: ExternalAgentLink,
        previous: &ExternalAgentState,
        mut current: ExternalAgentState,
        replacements: Vec<Value>,
    ) -> Result<(), AppError> {
        // A pending user message makes any suggestions from the prior native
        // prompt stale, even if the peer can't withdraw them after reconnecting.
        current.details.suggestions.clear();
        self.state = current;
        for update in replacements {
            if let Some(message) = MessageUpdate::parse(&update)
                && !self
                    .messages
                    .apply(MessageTarget::Round(turn, &link), message, false)
                    .await?
            {
                super::state::record_idle_message(&mut self.state, &update);
            }
        }
        if &self.state != previous {
            self.persist_state(&turn.round).await?;
        }
        self.messages
            .flush(MessageTarget::Round(turn, &link))
            .await?;
        self.link = Some(link);
        Ok(())
    }

    pub(super) fn begin_turn_command(&mut self, command: Option<String>) {
        self.routed_command = command;
        self.pre_turn_context = self.state.context;
        self.pre_turn_options = self.state.options.clone();
        self.pre_turn_plans = self.state.plans.clone();
        self.emitted_visible_output = false;
        self.observed_compactions.clear();
        self.emitted_compactions.clear();
        self.observed_non_compacted_compaction = false;
        self.turn_session_messages.clear();
        self.emitted_notices.clear();
    }

    pub(super) async fn update(
        &mut self,
        turn: &ExternalTurn,
        root: &str,
        source: &str,
        update: &Value,
    ) -> Result<(), AppError> {
        if !self.accepts_session(root, source) {
            return Ok(());
        }
        let previous_active_subagents = if turn
            .executor
            .plugin_manager()
            .has_subscription(agena_plugin_host::HookSubscription::SUBAGENT_STOP)
            && matches!(
                update["sessionUpdate"].as_str(),
                Some("subagent_update" | "subagent_state_update" | "subagent_removed")
            ) {
            Some(
                self.state
                    .details
                    .subagents
                    .iter()
                    .filter(|(_, child)| {
                        matches!(child.state.as_deref(), Some("running" | "requires_action"))
                    })
                    .map(|(id, child)| (id.clone(), child.title.clone()))
                    .collect::<Vec<_>>(),
            )
        } else {
            None
        };
        if super::state::apply_native_update(&mut self.state, root, source, update) {
            let mut state_dirty = true;
            match update["sessionUpdate"].as_str() {
                Some("subagent_update") => {
                    if let Some(child_id) = update["sessionId"]
                        .as_str()
                        .map(str::trim)
                        .filter(|id| !id.is_empty() && *id != root)
                    {
                        let changed = self
                            .subagents
                            .sync_metadata(turn, root, child_id, &mut self.state)
                            .await?;
                        if changed {
                            self.refresh_session_link_tools(turn, child_id).await?;
                        }
                    }
                }
                Some("state_update") if source != root => {
                    self.subagents
                        .sync_metadata(turn, root, source, &mut self.state)
                        .await?;
                }
                Some(
                    "user_message"
                    | "user_message_chunk"
                    | "session_message"
                    | "session_message_chunk"
                    | "agent_message"
                    | "agent_message_chunk"
                    | "agent_thought"
                    | "agent_thought_chunk",
                ) if source != root => {
                    self.subagents
                        .apply_message(turn, root, source, update, &mut self.state)
                        .await?;
                }
                _ => {}
            }
            if state_dirty {
                self.persist_state(&turn.round).await?;
                state_dirty = false;
            }
            let _ = state_dirty;
            if let Some(previous_active) = previous_active_subagents {
                for (id, prev_title) in previous_active {
                    let next = self.state.details.subagents.get(&id);
                    let settled_status = match next.and_then(|child| child.state.as_deref()) {
                        Some("running" | "requires_action") => None,
                        Some(status) => Some(status.to_owned()),
                        None => Some("completed".to_owned()),
                    };
                    if let Some(status) = settled_status {
                        let name = next
                            .and_then(|child| child.title.clone())
                            .or(prev_title)
                            .unwrap_or_else(|| id.clone());
                        let child_session_id = next
                            .and_then(|child| child.agena_session_id)
                            .or_else(|| self.subagents.session_id_for(&id).map(SessionId::get))
                            .unwrap_or(0);
                        turn.executor
                            .plugin_manager()
                            .broadcast_subagent_stop(agena_plugin_host::SubagentStopInput {
                                session_id: turn.control.session.get(),
                                child_session_id,
                                name,
                                status,
                            })
                            .await;
                    }
                }
            }
            match update["sessionUpdate"].as_str() {
                Some("terminal_update" | "terminal_output_chunk") => {
                    if let Some(id) = update["terminalId"].as_str() {
                        if source == root {
                            for tool in self.tools.values_mut().flatten().filter(|tool| {
                                tool.source == source
                                    && tool
                                        .native
                                        .items
                                        .iter()
                                        .any(|item| item["terminal_id"] == id)
                            }) {
                                tool.record_snapshot(turn, &self.state.details).await?;
                            }
                        } else {
                            self.subagents
                                .refresh_terminal(turn, source, id, &self.state.details)
                                .await?;
                        }
                    }
                }
                Some("notice") => {
                    if let Some(notice) = self.state.details.notices.last().cloned() {
                        if source == root {
                            self.emit_native_notice(turn, &notice).await?;
                        } else if self
                            .subagents
                            .emit_notice(turn, root, source, &notice, &mut self.state)
                            .await?
                        {
                            self.persist_state(&turn.round).await?;
                        }
                    }
                }
                Some("compaction_update" | "compaction_summary_chunk") if source == root => {
                    if let Some(id) = update["compactionId"]
                        .as_str()
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        && !self.observed_compactions.iter().any(|seen| seen == id)
                    {
                        self.observed_compactions.push(id.to_owned());
                    }
                }
                Some("session_message" | "session_message_chunk") if source == root => {
                    if let Some(id) = update["messageId"]
                        .as_str()
                        .map(str::trim)
                        .filter(|id| !id.is_empty())
                        && !self.turn_session_messages.iter().any(|seen| seen == id)
                    {
                        self.turn_session_messages.push(id.to_owned());
                    }
                }
                _ => {}
            }
            return Ok(());
        }
        if matches!(
            update["sessionUpdate"].as_str(),
            Some("tool_call" | "tool_call_update" | "tool_call_content_chunk")
        ) {
            if root != source {
                if self
                    .subagents
                    .update_tool(turn, root, source, update, &mut self.state)
                    .await?
                {
                    self.persist_state(&turn.round).await?;
                }
                return Ok(());
            }
            self.flush_terminal_compactions(turn).await?;
            return self.update_tool(turn, root, source, update).await;
        }
        if root != source {
            return Ok(());
        }
        let reasoning = match update["sessionUpdate"].as_str() {
            Some("agent_message_chunk" | "agent_message") => false,
            Some("agent_thought_chunk" | "agent_thought") => true,
            _ => return Ok(()),
        };
        self.flush_terminal_compactions(turn).await?;
        let content = &update["content"];
        if let Some(update) = MessageUpdate::parse(update) {
            self.finish_text().await?;
            let link = self.link.as_ref().ok_or_else(|| {
                AppError::Internal("missing native assistant document identity".into())
            })?;
            if self
                .messages
                .apply(MessageTarget::Round(turn, link), update, true)
                .await?
            {
                self.emitted_visible_output = true;
            }
            return Ok(());
        }
        if let Some(blocks) = content.as_array() {
            for block in blocks {
                self.append_content(turn, reasoning, block).await?;
            }
        } else {
            self.append_content(turn, reasoning, content).await?;
        }
        Ok(())
    }

    async fn append_content(
        &mut self,
        turn: &ExternalTurn,
        reasoning: bool,
        content: &Value,
    ) -> Result<(), AppError> {
        let text;
        let value = match content["type"].as_str() {
            Some("text") => content["text"].as_str().unwrap_or_default(),
            Some("resource_link") => {
                text = resource_label(content);
                &text
            }
            Some("resource") if content["resource"]["text"].is_string() => {
                let resource = &content["resource"];
                text = format!(
                    "{}\n{}",
                    resource_label(resource),
                    bounded(
                        resource["text"].as_str().unwrap_or_default(),
                        TOOL_OUTPUT_BYTES
                    )
                );
                &text
            }
            Some("image" | "audio" | "resource") if !reasoning => {
                if let Some(media) = NativeMedia::from_content(content) {
                    self.finish_text().await?;
                    self.emitted_visible_output = true;
                    return publish_media_reply(turn, media).await;
                }
                "[Unsupported ACP attachment]"
            }
            _ => return Ok(()),
        };
        if value.is_empty() {
            return Ok(());
        }
        self.emitted_visible_output = true;
        if !self
            .output
            .as_ref()
            .is_some_and(|(kind, _)| *kind == reasoning)
        {
            self.finish_text().await?;
            let command = RequestId::new();
            let output = persist(|| turn.round.begin_text(command, reasoning))
                .await
                .map_err(kernel_error)?
                .value;
            self.output = Some((reasoning, output));
        }
        if let Some((_, output)) = &self.output {
            append_text_chunks(output, value)
                .await
                .map_err(kernel_error)?;
        }
        Ok(())
    }

    async fn persist_state(&self, round: &RoundHandle) -> Result<(), AppError> {
        let command = RequestId::new();
        let snapshot = self
            .state
            .bounded_snapshot(super::state::MAX_STATE_SNAPSHOT_BYTES);
        persist(|| round.record_external_agent_state(command, snapshot.clone()))
            .await
            .map_err(kernel_error)
    }

    async fn update_tool(
        &mut self,
        turn: &ExternalTurn,
        root: &str,
        source: &str,
        update: &Value,
    ) -> Result<(), AppError> {
        let Some(id) = update["toolCallId"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 4092)
        else {
            return Ok(());
        };
        let child = (root != source).then_some(source);
        let key = (source.to_owned(), id.to_owned());
        if let Some(Some(tool)) = self.tools.get_mut(&key) {
            tool.native.patch(update);
        } else if !self.tools.contains_key(&key) {
            if child.is_none() {
                self.flush_messages(turn).await?;
                self.finish_text().await?;
            }
            let name = extract_acp_tool_name(update);
            if name.is_some_and(|name| {
                name.starts_with("mcp__agena__") || is_injected_agena_mcp_tool_name(name)
            }) || super::is_injected_agena_mcp_tool_call(update)
            {
                if child.is_none() {
                    turn.note_root_mcp_tool_from_update(id, name, update);
                }
                self.tools.insert(key, None);
                return Ok(());
            }
            let title = native_tool_title(update).unwrap_or("Tool call");
            let child_label = child.map(|child| self.child_label(child).unwrap_or(child));
            let label = match child_label {
                Some(child) => format!("{} · {child}", turn.agent.label()),
                None => turn.agent.label().to_owned(),
            };
            let call_id = match child {
                Some(child) => {
                    let mut hash = Sha256::new();
                    hash.update(child.len().to_be_bytes());
                    hash.update(child);
                    hash.update(id);
                    format!("acp-child:{}", hex::encode(hash.finalize()))
                }
                None => format!("acp:{id}"),
            };
            let native = NativeToolBody::new(turn.agent.clone(), &label, title, child, update);
            let command = RequestId::new();
            let call = ToolStart {
                call_id,
                name: native.title.clone(),
                input: native.input.clone(),
            };
            let handle = persist(|| turn.round.begin_provider_tool(command, call.clone()))
                .await
                .map_err(kernel_error)?
                .value;
            self.tools.insert(
                key.clone(),
                Some(NativeTool {
                    handle,
                    native,
                    source: source.into(),
                    preview: None,
                }),
            );
            self.emitted_visible_output = true;
        }
        let referenced_subagents: Vec<String> = self
            .tools
            .get(&key)
            .and_then(|slot| slot.as_ref())
            .map(|tool| {
                tool.native
                    .items
                    .iter()
                    .filter(|item| item["type"] == "session")
                    .filter_map(|item| item["session_id"].as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let mut subagent_linked = false;
        for child_id in referenced_subagents {
            if self.state.details.subagents.contains_key(&child_id)
                && self
                    .subagents
                    .ensure_session(turn, root, &child_id, &mut self.state)
                    .await?
                    .1
            {
                subagent_linked = true;
            }
        }
        if subagent_linked {
            self.persist_state(&turn.round).await?;
        }
        let Some(slot) = self.tools.get_mut(&key) else {
            return Ok(());
        };
        let phase = super::acp_tool_status_phase(update["status"].as_str());
        if let Some(phase) = phase {
            if child.is_none() {
                turn.note_root_mcp_tool_finish(id);
            }
            if let Some(tool) = slot.take() {
                tool.finish(turn, &self.state.details, phase).await?;
            }
        } else if let Some(tool) = slot.as_mut()
            && [
                "content",
                "title",
                "name",
                "kind",
                "locations",
                "rawInput",
                "args",
                "rawOutput",
            ]
            .into_iter()
            .any(|key| update.get(key).is_some())
        {
            tool.record_snapshot(turn, &self.state.details).await?;
        }
        Ok(())
    }

    pub(super) async fn begin_child_mcp_tool(
        &mut self,
        turn: &ExternalTurn,
        native_id: &str,
        name: String,
        input: Value,
    ) -> Result<Option<ChildMcpToolTarget>, AppError> {
        let Some(root) = self.link.as_ref().map(|link| link.native_id.clone()) else {
            return Ok(None);
        };
        let (target, state_changed) = self
            .subagents
            .begin_mcp_tool(turn, &root, native_id, name, input, &mut self.state)
            .await?;
        if state_changed {
            self.persist_state(&turn.round).await?;
        }
        Ok(target)
    }

    pub(super) async fn flush_messages(&mut self, turn: &ExternalTurn) -> Result<(), AppError> {
        if let Some(link) = &self.link {
            self.messages
                .flush(MessageTarget::Round(turn, link))
                .await?;
        }
        Ok(())
    }

    pub(super) async fn finish_text(&mut self) -> Result<(), AppError> {
        if let Some((_, output)) = self.output.take() {
            let command = RequestId::new();
            persist(|| output.finish(command))
                .await
                .map_err(kernel_error)?;
        }
        Ok(())
    }

    pub(super) async fn finish_turn(
        &mut self,
        turn: &ExternalTurn,
        succeeded: bool,
    ) -> Result<(), AppError> {
        self.flush_messages(turn).await?;
        self.finish_text().await?;
        for tool in std::mem::take(&mut self.tools).into_values().flatten() {
            tool.finish(turn, &self.state.details, ToolPhase::Interrupted)
                .await?;
        }
        self.subagents
            .finish_turn(turn, &self.state, succeeded)
            .await?;
        self.flush_terminal_compactions(turn).await?;
        if !succeeded {
            return Ok(());
        }
        let pending_compactions = std::mem::take(&mut self.observed_compactions);
        for id in pending_compactions {
            if self.emitted_compactions.contains(&id) {
                continue;
            }
            if let Some(mut compaction) = self
                .state
                .details
                .compactions
                .iter()
                .find(|item| item.id == id)
                .cloned()
            {
                if !is_terminal_compaction_status(&compaction.status) {
                    compaction.status = "completed".into();
                }
                self.emit_native_compaction(turn, &compaction).await?;
            }
        }
        let session_message_ids = std::mem::take(&mut self.turn_session_messages);
        for id in session_message_ids {
            if let Some(message) = self
                .state
                .details
                .messages
                .iter()
                .find(|entry| entry.id == id && entry.role == "inter_session")
                .cloned()
            {
                let body = message.text.trim();
                if body.is_empty() {
                    continue;
                }
                let title = match &self.routed_command {
                    Some(cmd) => format!("{} · /{cmd}", turn.agent.label()),
                    None => turn.agent.label().to_owned(),
                };
                let summary = first_nonempty_line(body, 240);
                let detail = (body != summary).then(|| body.to_owned());
                let encoded = serde_json::to_string(&NoticePart {
                    kind: "external_agent_message".into(),
                    summary,
                    detail,
                    title: Some(title),
                })?;
                let command = RequestId::new();
                persist(|| turn.attempt.notice(command, encoded.clone()))
                    .await
                    .map_err(kernel_error)?;
                self.emitted_visible_output = true;
            }
        }
        if !self.emitted_visible_output
            && let Some(cmd) = self.routed_command.take()
        {
            self.emit_silent_command_feedback(turn, &cmd).await?;
        } else if let Some(cmd) = self.routed_command.take()
            && cmd.eq_ignore_ascii_case("compact")
            && !self.observed_non_compacted_compaction
        {
            self.refresh_context_after_compaction(&turn.round).await?;
        }
        Ok(())
    }

    async fn emit_native_notice(
        &mut self,
        turn: &ExternalTurn,
        notice: &ExternalAgentNotice,
    ) -> Result<(), AppError> {
        let dedupe_key = (
            notice.severity.clone(),
            notice.title.clone(),
            notice.description.clone(),
            notice.session_id.clone(),
        );
        if !self.emitted_notices.insert(dedupe_key) {
            return Ok(());
        }
        let child_label = notice
            .session_id
            .as_deref()
            .map(|id| self.child_label(id).unwrap_or(id).to_owned());
        let part =
            build_external_agent_notice_part(turn.agent.label(), child_label.as_deref(), notice);
        let encoded = serde_json::to_string(&part)?;
        let command = RequestId::new();
        persist(|| turn.attempt.notice(command, encoded.clone()))
            .await
            .map_err(kernel_error)?;
        self.emitted_visible_output = true;
        Ok(())
    }

    async fn flush_terminal_compactions(&mut self, turn: &ExternalTurn) -> Result<(), AppError> {
        if self.observed_compactions.is_empty() {
            return Ok(());
        }
        let observed = self.observed_compactions.clone();
        for id in observed {
            if self.emitted_compactions.contains(&id) {
                continue;
            }
            if let Some(compaction) = self
                .state
                .details
                .compactions
                .iter()
                .find(|item| item.id == id)
                .cloned()
                && is_terminal_compaction_status(&compaction.status)
            {
                self.emit_native_compaction(turn, &compaction).await?;
            }
        }
        Ok(())
    }

    async fn emit_native_compaction(
        &mut self,
        turn: &ExternalTurn,
        compaction: &ExternalAgentCompaction,
    ) -> Result<(), AppError> {
        if !self.emitted_compactions.insert(compaction.id.clone()) {
            return Ok(());
        }
        let content = build_external_agent_compaction_content(
            turn.agent.id(),
            turn.agent.label(),
            compaction,
            self.pre_turn_context.as_ref(),
            self.state.context.as_ref(),
        );
        if content.outcome.as_deref() == Some("compacted") {
            self.refresh_context_after_compaction(&turn.round).await?;
        } else if matches!(
            content.outcome.as_deref(),
            Some("unchanged" | "failed" | "cancelled")
        ) {
            self.observed_non_compacted_compaction = true;
        }
        let encoded = compaction_notice_text(&content)?;
        let command = RequestId::new();
        persist(|| turn.attempt.notice(command, encoded.clone()))
            .await
            .map_err(kernel_error)?;
        self.emitted_visible_output = true;
        if turn
            .executor
            .plugin_manager()
            .has_subscription(agena_plugin_host::HookSubscription::COMPACTION_AFTER)
        {
            turn.executor
                .plugin_manager()
                .broadcast_compaction_after(agena_plugin_host::CompactionAfterInput {
                    session_id: turn.control.session.get(),
                    model: turn.agent.run_identity().to_string(),
                    automatic: self
                        .routed_command
                        .as_deref()
                        .is_none_or(|cmd| !cmd.eq_ignore_ascii_case("compact")),
                    status: compaction.status.clone(),
                })
                .await;
        }
        Ok(())
    }

    async fn emit_silent_command_feedback(
        &mut self,
        turn: &ExternalTurn,
        command_name: &str,
    ) -> Result<(), AppError> {
        if command_name.eq_ignore_ascii_case("compact") {
            let content = build_silent_external_agent_compaction_content(
                turn.agent.id(),
                turn.agent.label(),
                command_name,
                self.pre_turn_context.as_ref(),
                self.state.context.as_ref(),
            );
            self.refresh_context_after_compaction(&turn.round).await?;
            let encoded = compaction_notice_text(&content)?;
            let command = RequestId::new();
            persist(|| turn.attempt.notice(command, encoded.clone()))
                .await
                .map_err(kernel_error)?;
            self.emitted_visible_output = true;
            if turn
                .executor
                .plugin_manager()
                .has_subscription(agena_plugin_host::HookSubscription::COMPACTION_AFTER)
            {
                turn.executor
                    .plugin_manager()
                    .broadcast_compaction_after(agena_plugin_host::CompactionAfterInput {
                        session_id: turn.control.session.get(),
                        model: turn.agent.run_identity().to_string(),
                        automatic: false,
                        status: "completed".into(),
                    })
                    .await;
            }
            return Ok(());
        }

        let summary = silent_command_summary(
            turn.agent.label(),
            command_name,
            &self.pre_turn_options,
            &self.state.options,
            self.pre_turn_context.as_ref(),
            self.state.context.as_ref(),
            &self.pre_turn_plans,
            &self.state.plans,
        );
        let encoded = serde_json::to_string(&NoticePart {
            kind: "external_agent_command".into(),
            summary,
            detail: None,
            title: Some(format!("{} · /{command_name}", turn.agent.label())),
        })?;
        let command = RequestId::new();
        persist(|| turn.attempt.notice(command, encoded.clone()))
            .await
            .map_err(kernel_error)?;
        self.emitted_visible_output = true;
        Ok(())
    }

    pub(super) fn accepts_session(&self, root: &str, source: &str) -> bool {
        super::state::accepts_session(&self.state, root, source)
    }

    pub(super) fn snapshot_state(&self) -> ExternalAgentState {
        self.state.clone()
    }

    async fn refresh_context_after_compaction(
        &mut self,
        round: &RoundHandle,
    ) -> Result<(), AppError> {
        let Some(reset) = post_compaction_context_reset(self.pre_turn_context, self.state.context)
        else {
            return Ok(());
        };
        self.state.context = Some(reset);
        self.pre_turn_context = Some(reset);
        self.persist_state(round).await
    }

    pub(super) fn cursor_tail(&self) -> Option<ExternalAgentCursorEntity> {
        self.state.cursor_tail.clone()
    }

    pub(super) async fn record_cursor_tail(
        &mut self,
        round: &RoundHandle,
        tail: Option<ExternalAgentCursorEntity>,
    ) -> Result<(), AppError> {
        if self.state.cursor_tail != tail {
            self.state.cursor_tail = tail;
            self.persist_state(round).await?;
        }
        Ok(())
    }

    async fn refresh_session_link_tools(
        &mut self,
        turn: &ExternalTurn,
        child_id: &str,
    ) -> Result<(), AppError> {
        for tool in self.tools.values_mut().flatten().filter(|tool| {
            tool.native
                .items
                .iter()
                .any(|item| item["type"] == "session" && item["session_id"] == child_id)
        }) {
            tool.record_snapshot(turn, &self.state.details).await?;
        }
        Ok(())
    }

    pub(super) fn child_label(&self, source: &str) -> Option<&str> {
        self.state.details.subagents.get(source)?.title.as_deref()
    }

    pub(super) fn mirrored_subagent_ids(&self) -> std::collections::HashSet<String> {
        self.state
            .details
            .subagents
            .iter()
            .filter(|(_, child)| child.agena_session_id.is_some())
            .map(|(id, _)| id.clone())
            .collect()
    }

    pub(super) fn has_native_background(&self) -> bool {
        self.state
            .details
            .subagents
            .values()
            .any(|child| matches!(child.state.as_deref(), Some("running" | "requires_action")))
    }
}

struct NativeTool {
    handle: ToolHandle,
    native: NativeToolBody,
    source: String,
    preview: Option<NativeToolPreview>,
}

impl NativeTool {
    async fn raw_output(
        &self,
        turn: &ExternalTurn,
        details: &agena_domain::ExternalAgentDetails,
        attachments: Vec<AttachmentItem>,
    ) -> RawOutput {
        let mut content = self.native.items.clone();
        let mut remaining = TOOL_OUTPUT_BYTES;
        for item in &mut content {
            if item["type"] == "session" {
                if let Some(id) = item["session_id"].as_str()
                    && let Some(subagent) = details.subagents.get(id)
                {
                    if let Some(agena_id) = subagent.agena_session_id {
                        item["agena_session_id"] = json!(agena_id);
                    }
                    if let Some(title) = subagent.title.as_deref() {
                        item["title"] = json!(title);
                    }
                }
                continue;
            }
            if item["type"] != "terminal" || remaining == 0 {
                continue;
            }
            let Some(id) = item["terminal_id"].as_str() else {
                continue;
            };
            if let Some(display) = details
                .terminals
                .iter()
                .find(|terminal| terminal.session_id == self.source && terminal.id == id)
            {
                let output = bounded(&display.output, remaining);
                remaining -= output.len();
                item["output"] = json!(output);
                item["exit_code"] = json!(display.exit_code);
                item["command"] = json!(display.command);
            } else if let Some((output, exit_code)) = turn.native_terminal_output(id).await {
                let output = bounded(&output, remaining);
                remaining -= output.len();
                item["output"] = json!(output);
                item["exit_code"] = json!(exit_code);
            }
        }
        link_referenced_subagent_sessions(&self.native, details, &mut content);
        RawOutput {
            payload: Some(json!({
                "text":self.native.text,
                "external_agent":{
                    "content": content,
                    "locations":self.native.input["locations"],
                    "output": self.native.output,
                    "preview_id": self.preview.as_ref().map(|preview| preview.stream.id()),
                }
            })),
            attachments,
            ..Default::default()
        }
    }

    async fn record_snapshot(
        &mut self,
        turn: &ExternalTurn,
        details: &agena_domain::ExternalAgentDetails,
    ) -> Result<(), AppError> {
        let raw = self.raw_output(turn, details, Vec::new()).await;
        let mut blocks = BuiltinHumanRenderer::external_agent_blocks(&raw).unwrap_or_default();
        // The outgoing and incoming previews can both exist during a patch.
        let mut remaining = MAX_DOCUMENT_BYTES / 2 - 1024;
        blocks.retain(|block| {
            if matches!(
                block,
                agena_domain::ViewBlock::Content { .. }
                    | agena_domain::ViewBlock::ShellProcess { .. }
                    | agena_domain::ViewBlock::MonitorSubscription { .. }
                    | agena_domain::ViewBlock::AgentSession { .. }
                    | agena_domain::ViewBlock::BrowserPage { .. }
            ) {
                return false;
            }
            let size = serde_json::to_vec(block).map_or(usize::MAX, |bytes| bytes.len() + 1);
            if let Some(left) = remaining.checked_sub(size) {
                remaining = left;
                true
            } else {
                false
            }
        });
        if self.preview.is_none() && !blocks.is_empty() {
            let command = RequestId::new();
            let stream = persist(|| self.handle.begin_document(command))
                .await
                .map_err(kernel_error)?
                .value;
            self.preview = Some(NativeToolPreview {
                stream,
                blocks: Vec::new(),
            });
        }
        if let Some(preview) = self.preview.as_mut() {
            preview.update(blocks).await?;
        }
        Ok(())
    }

    async fn finish(
        self,
        turn: &ExternalTurn,
        details: &agena_domain::ExternalAgentDetails,
        phase: ToolPhase,
    ) -> Result<(), AppError> {
        self.finish_for_session(turn, turn.control.session, details, phase, true)
            .await
    }

    async fn finish_for_session(
        mut self,
        turn: &ExternalTurn,
        target_session: SessionId,
        details: &agena_domain::ExternalAgentDetails,
        phase: ToolPhase,
        notify_hooks: bool,
    ) -> Result<(), AppError> {
        let mut media = std::mem::take(&mut self.native.media);
        if media.is_empty() {
            let tool_name = self.native.input["name"].as_str();
            for path in extract_generated_image_paths(
                tool_name,
                &self.native.input,
                &self.native.output,
                &self.native.text,
            ) {
                media.push(NativeMedia::from_local_image_path(path));
            }
        }
        let (attachments, blobs) =
            materialize_media_for_session(turn, target_session, media).await?;
        let raw = self.raw_output(turn, details, attachments).await;
        let raw_input = self.native.input.clone();
        let tool_title = self.native.title.clone();
        let input = StructuredObject::try_from(self.native.input).map_err(AppError::Internal)?;
        let invocation = ToolInvocation::new(self.native.title, input);
        let outcome = ToolResult {
            phase,
            value: json!({"raw_output": raw.clone(), "invocation": invocation}),
        };
        let command = RequestId::new();
        persist(|| {
            self.handle
                .complete_with_blobs(command, outcome.clone(), &blobs)
        })
        .await
        .map_err(kernel_error)?;
        if notify_hooks {
            notify_external_native_tool_hooks(turn, &tool_title, raw_input, &raw, phase).await;
        }
        Ok(())
    }
}

struct NativeToolPreview {
    stream: DocumentOutput,
    blocks: Vec<ViewBlock>,
}

impl NativeToolPreview {
    async fn update(&mut self, next: Vec<ViewBlock>) -> Result<(), AppError> {
        for old in &self.blocks {
            let Some(id) = old.block_id() else { continue };
            if !next.iter().any(|block| block.block_id() == Some(id)) {
                let mutation = DocumentMutation::Remove {
                    block_id: id.to_owned(),
                };
                persist(|| self.stream.apply(mutation.clone()))
                    .await
                    .map_err(kernel_error)?;
            }
        }
        let mut after = None;
        for block in &next {
            let Some(id) = block.block_id() else { continue };
            let mutation = match self.blocks.iter().find(|old| old.block_id() == Some(id)) {
                Some(old) if old == block => None,
                Some(_) => Some(DocumentMutation::Replace {
                    block: block.clone(),
                }),
                None => Some(DocumentMutation::Insert {
                    after,
                    block: block.clone(),
                }),
            };
            if let Some(mutation) = mutation {
                persist(|| self.stream.apply(mutation.clone()))
                    .await
                    .map_err(kernel_error)?;
            }
            after = Some(id.to_owned());
        }
        self.blocks = next;
        Ok(())
    }
}

struct NativeToolBody {
    title: String,
    label: String,
    input: Value,
    output: Value,
    text: String,
    text_truncated: bool,
    last_was_text: bool,
    items: Vec<Value>,
    media: Vec<NativeMedia>,
    diff_remaining: usize,
    media_remaining: usize,
}

impl NativeToolBody {
    fn new(
        agent: ExternalAgent,
        label: &str,
        title: &str,
        child: Option<&str>,
        update: &Value,
    ) -> Self {
        let mut result = Self {
            title: format!("{label} · {}", bounded(title, TITLE_BYTES)),
            label: label.to_owned(),
            input: json!({"agent":agent}),
            output: Value::Null,
            text: String::new(),
            text_truncated: false,
            last_was_text: false,
            items: Vec::new(),
            media: Vec::new(),
            diff_remaining: TOOL_DIFF_BYTES,
            media_remaining: MEDIA_BASE64_BYTES,
        };
        if let Some(child) = child {
            result.input["session_id"] = json!(child);
        }
        result.patch(update);
        result
    }

    fn patch(&mut self, update: &Value) {
        if let Some(title) = update["title"]
            .as_str()
            .map(str::trim)
            .filter(|title| !title.is_empty())
        {
            self.title = format!("{} · {}", self.label, bounded(title, TITLE_BYTES));
        } else if self.title == format!("{} · Tool call", self.label)
            && let Some(fallback) = native_tool_title(update)
        {
            self.title = format!("{} · {}", self.label, bounded(fallback, TITLE_BYTES));
        }
        if let Some(name) = extract_acp_tool_name(update)
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            self.input["name"] = json!(bounded(name, 160));
        }
        if let Some(kind) = update["kind"].as_str() {
            self.input["kind"] = json!(bounded(kind, 80));
        }
        if let Some(value) = update
            .get("rawInput")
            .filter(|value| !value.is_null())
            .or_else(|| update.get("args").filter(|value| !value.is_null()))
        {
            self.input["raw_input"] = bounded_json_value(value);
        }
        if let Some(locations) = update.get("locations") {
            self.input["locations"] = Value::Array(
                locations
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|item| {
                        let path = bounded(item["path"].as_str()?, 2048);
                        let line = item["line"].as_u64().filter(|line| *line > 0);
                        Some(json!({"path":path,"line":line}))
                    })
                    .take(MAX_CONTENT_ITEMS)
                    .collect(),
            );
        }
        if let Some(raw) = update.get("rawOutput") {
            self.output = bounded_json_value(raw);
        }
        if let Some(content) = update.get("content") {
            if update["sessionUpdate"] == "tool_call_content_chunk" {
                self.append_item(content, true);
            } else if content.is_array() || content.is_null() {
                let preserved_sessions: Vec<Value> = self
                    .items
                    .iter()
                    .filter(|item| item["type"] == "session")
                    .cloned()
                    .collect();
                self.text.clear();
                self.text_truncated = false;
                self.last_was_text = false;
                self.items.clear();
                self.media.clear();
                self.diff_remaining = TOOL_DIFF_BYTES;
                self.media_remaining = MEDIA_BASE64_BYTES;
                for part in content.as_array().into_iter().flatten() {
                    self.append_item(part, false);
                }
                if !preserved_sessions.is_empty()
                    && !self.items.iter().any(|item| item["type"] == "session")
                {
                    for session_item in preserved_sessions {
                        if self.items.len() + self.media.len() < MAX_CONTENT_ITEMS {
                            self.items.push(session_item);
                        }
                    }
                }
            }
        }
    }

    fn append_item(&mut self, part: &Value, streamed: bool) {
        let content = &part["content"];
        if part["type"] == "content" && content["type"] == "text" {
            if let Some(text) = content["text"].as_str().filter(|text| !text.is_empty()) {
                self.append_text(text, streamed && self.last_was_text);
                self.last_was_text = true;
            }
            return;
        }
        self.last_was_text = false;
        if self.items.len() + self.media.len() >= MAX_CONTENT_ITEMS {
            return;
        }

        let item =
            match part["type"].as_str() {
                Some("diff") => self.capture_diff(part),
                Some("terminal") => content_id(part, "terminalId")
                    .map(|id| json!({"type":"terminal","terminal_id":id})),
                Some("session") => content_id(part, "sessionId")
                    .map(|id| json!({"type":"session","session_id":id})),
                Some("content") => match content["type"].as_str() {
                    Some("resource_link") => {
                        Some(json!({"type":"resource","text":resource_label(content)}))
                    }
                    Some("resource") if content["resource"]["text"].is_string() => {
                        let resource = &content["resource"];
                        let text = resource["text"].as_str().unwrap_or_default();
                        let text = format!("{}\n{}", resource_label(resource), bounded(text, 4096));
                        Some(json!({"type":"resource","text":text}))
                    }
                    _ => {
                        if self.media.len() < 8
                            && let Some(size) = NativeMedia::encoded_size(content)
                            && size <= self.media_remaining
                            && let Some(media) = NativeMedia::from_content(content)
                        {
                            self.media_remaining -= size;
                            self.media.push(media);
                        }
                        None
                    }
                },
                _ => None,
            };
        if let Some(item) = item {
            self.items.push(item);
        }
    }

    fn append_text(&mut self, text: &str, adjacent: bool) {
        const MARKER: &str = "\n[Tool output truncated.]";
        if self.text_truncated {
            return;
        }
        let separator = !adjacent && !self.text.is_empty();
        let remaining = TOOL_OUTPUT_BYTES.saturating_sub(self.text.len() + usize::from(separator));
        let prefix = truncate_utf8_prefix(text, remaining);
        if separator && remaining > 0 {
            self.text.push('\n');
        }
        self.text.push_str(prefix.text);
        if prefix.truncated {
            truncate(&mut self.text, TOOL_OUTPUT_BYTES - MARKER.len());
            self.text.push_str(MARKER);
            self.text_truncated = true;
        }
    }

    fn capture_diff(&mut self, part: &Value) -> Option<Value> {
        if part["changes"].is_array() {
            return capture_v2_diff(part, &mut self.diff_remaining);
        }
        let path = bounded(part["path"].as_str()?, 2048);
        let mut truncated = false;
        let mut capture = |side: &str| {
            part[side].as_str().map(|text| {
                let preview = bounded(text, self.diff_remaining);
                self.diff_remaining -= preview.len();
                truncated |= preview.len() != text.len();
                preview
            })
        };
        let old_text = capture("oldText");
        let new_text = capture("newText");
        (old_text.is_some() || new_text.is_some()).then(|| {
            json!({
                "type":"diff",
                "path": path,
                "old_text": old_text,
                "new_text": new_text,
                "truncated": truncated,
            })
        })
    }
}

pub(super) fn capture_v2_diff(part: &Value, remaining: &mut usize) -> Option<Value> {
    let changes = part["changes"].as_array()?;
    let mut truncated = changes.len() > MAX_CONTENT_ITEMS;
    let mut captured = Vec::new();
    for change in changes.iter().take(MAX_CONTENT_ITEMS) {
        let Some(path) = change["path"].as_str().filter(|path| !path.is_empty()) else {
            continue;
        };
        let Some(operation) = change["operation"]
            .as_str()
            .filter(|operation| !operation.is_empty())
        else {
            continue;
        };
        let mut capture = |text: &str, limit| {
            let preview = bounded(text, limit);
            truncated |= preview.len() != text.len();
            preview
        };
        let item = json!({
            "path": capture(path, 4096),
            "operation": capture(operation, 80),
            "old_path": change["oldPath"].as_str().map(|path| capture(path, 4096)),
            "file_type": change["fileType"].as_str().map(|kind| capture(kind, 80)),
            "mime_type": change["mimeType"].as_str().map(|mime| capture(mime, 128)),
        });
        let bytes = serde_json::to_vec(&item).ok()?.len();
        let Some(left) = remaining.checked_sub(bytes) else {
            truncated = true;
            break;
        };
        *remaining = left;
        captured.push(item);
    }
    if captured.is_empty() {
        return None;
    }
    let patch = if part["patch"]["format"] == "git_patch" {
        part["patch"]["text"].as_str().map(|text| {
            let preview = bounded(text, *remaining);
            *remaining -= preview.len();
            truncated |= preview.len() != text.len();
            preview
        })
    } else {
        None
    };
    Some(json!({"type":"diff", "changes": captured, "patch": patch, "truncated": truncated}))
}

pub(super) fn is_terminal_compaction_status(status: &str) -> bool {
    matches!(
        status.trim().to_ascii_lowercase().as_str(),
        "completed"
            | "complete"
            | "done"
            | "finished"
            | "succeeded"
            | "unchanged"
            | "skipped"
            | "failed"
            | "error"
            | "cancelled"
            | "canceled"
    )
}

pub(super) fn build_external_agent_notice_part(
    agent_label: &str,
    child_label: Option<&str>,
    notice: &ExternalAgentNotice,
) -> NoticePart {
    let kind = match notice.severity.trim().to_ascii_lowercase().as_str() {
        "error" => "external_agent_error",
        "warning" => "external_agent_warning",
        _ => "external_agent_notice",
    };
    let prefix = child_label.map(|child| format!("{child} · "));
    let prefixed_title = match &prefix {
        Some(prefix) => format!("{prefix}{}", notice.title.trim()),
        None => notice.title.trim().to_owned(),
    };
    if let Some(description) = notice
        .description
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty())
    {
        let summary = first_nonempty_line(description, 240);
        let detail = (description != summary).then(|| description.to_owned());
        NoticePart {
            kind: kind.into(),
            summary,
            detail,
            title: Some(prefixed_title),
        }
    } else {
        NoticePart {
            kind: kind.into(),
            summary: notice.title.trim().to_owned(),
            detail: None,
            title: Some(
                child_label
                    .map(|child| format!("{agent_label} · {child}"))
                    .unwrap_or_else(|| agent_label.to_owned()),
            ),
        }
    }
}

pub(super) fn build_external_agent_compaction_content(
    agent_id: &str,
    agent_label: &str,
    compaction: &ExternalAgentCompaction,
    before: Option<&ExternalAgentContextUsage>,
    after: Option<&ExternalAgentContextUsage>,
) -> CompactionContent {
    let normalized = compaction.status.trim().to_ascii_lowercase();
    let outcome = match normalized.as_str() {
        "in_progress" | "running" | "started" | "pending" => "running",
        "unchanged" | "skipped" => "unchanged",
        "failed" | "error" => "failed",
        "cancelled" | "canceled" => "cancelled",
        _ => "compacted",
    };
    let summary_trimmed = compaction.summary.trim();
    let error_trimmed = compaction
        .error
        .as_deref()
        .map(str::trim)
        .filter(|text| !text.is_empty());
    let checkpoint = compaction_token_checkpoint(before, after);
    let summary = if !summary_trimmed.is_empty() {
        Some(summary_trimmed.to_owned())
    } else if outcome == "failed" {
        error_trimmed
            .map(str::to_owned)
            .or_else(|| Some(format!("{agent_label} compaction failed.")))
    } else if outcome == "unchanged" || checkpoint.is_some() {
        None
    } else if outcome == "cancelled" {
        Some(format!("{agent_label} compaction was cancelled."))
    } else {
        Some(format!("{agent_label} compacted the conversation context."))
    };
    let mut extra = BTreeMap::new();
    extra.insert("run_kind".into(), json!("compaction"));
    extra.insert("external_agent".into(), json!(agent_id));
    extra.insert("compaction_id".into(), json!(compaction.id));
    CompactionContent {
        summary,
        checkpoint,
        outcome: Some(outcome.into()),
        detail: error_trimmed.map(str::to_owned),
        extra,
        ..Default::default()
    }
}

pub(super) fn build_silent_external_agent_compaction_content(
    agent_id: &str,
    agent_label: &str,
    command_name: &str,
    before: Option<&ExternalAgentContextUsage>,
    after: Option<&ExternalAgentContextUsage>,
) -> CompactionContent {
    let mut extra = BTreeMap::new();
    extra.insert("run_kind".into(), json!("compaction"));
    extra.insert("external_agent".into(), json!(agent_id));
    extra.insert("command".into(), json!(command_name));
    let checkpoint = compaction_token_checkpoint(before, after);
    let summary = if checkpoint.is_some() {
        None
    } else {
        Some(format!("{agent_label} compacted the conversation context."))
    };
    CompactionContent {
        summary,
        checkpoint,
        outcome: Some("compacted".into()),
        extra,
        ..Default::default()
    }
}

fn compaction_token_checkpoint(
    before: Option<&ExternalAgentContextUsage>,
    after: Option<&ExternalAgentContextUsage>,
) -> Option<Value> {
    let (before, after) = (before?, after?);
    // Only record a token reduction checkpoint when context usage strictly
    // decreased. Peers such as Antigravity emit `usage_update` with the
    // summarization LLM call's own usage (input + cached + output), which is
    // larger than `before.used_tokens`.
    if after.used_tokens >= before.used_tokens {
        return None;
    }
    Some(json!({
        "before_tokens": before.used_tokens,
        "after_tokens": after.used_tokens,
    }))
}

fn post_compaction_context_reset(
    before: Option<ExternalAgentContextUsage>,
    after: Option<ExternalAgentContextUsage>,
) -> Option<ExternalAgentContextUsage> {
    let after = after?;
    if after.used_tokens == 0 {
        return None;
    }
    let stale_or_inflated = match before {
        // Peers such as Antigravity emit `usage_update` for the compaction
        // summarization request itself (`after >= before`) or omit a post-compact
        // `usage_update` (`after == before`). Only retain `after` when the peer
        // explicitly reported a strictly lower post-compaction token count.
        Some(before) => after.used_tokens >= before.used_tokens,
        // Without a pre-turn baseline, any non-zero usage observed during a
        // compaction turn reflects the compaction request rather than the new
        // compacted context.
        None => true,
    };
    stale_or_inflated.then_some(ExternalAgentContextUsage {
        used_tokens: 0,
        window_tokens: after.window_tokens,
    })
}

#[allow(clippy::too_many_arguments)]
fn silent_command_summary(
    agent_label: &str,
    command_name: &str,
    before_options: &[ExternalAgentOption],
    after_options: &[ExternalAgentOption],
    before_context: Option<&ExternalAgentContextUsage>,
    after_context: Option<&ExternalAgentContextUsage>,
    before_plans: &BTreeMap<String, ExternalAgentPlan>,
    after_plans: &BTreeMap<String, ExternalAgentPlan>,
) -> String {
    let changed_options = after_options
        .iter()
        .filter_map(|option| {
            let previous = before_options.iter().find(|prior| prior.id == option.id);
            if previous.is_some_and(|prior| prior.current_value == option.current_value) {
                return None;
            }
            let choice_label = option
                .choices
                .iter()
                .find(|choice| choice.value == option.current_value)
                .map(|choice| choice.name.as_str())
                .filter(|label| !label.trim().is_empty())
                .unwrap_or(option.current_value.as_str());
            Some(format!("{}: {choice_label}", option.name))
        })
        .collect::<Vec<_>>();
    if !changed_options.is_empty() {
        return changed_options.join(" · ");
    }
    if before_context != after_context
        && let Some(after) = after_context
    {
        return match before_context {
            Some(before) if before.used_tokens != after.used_tokens => format!(
                "Context updated: {} → {} / {} tokens.",
                before.used_tokens, after.used_tokens, after.window_tokens
            ),
            _ => format!(
                "Context usage: {} / {} tokens.",
                after.used_tokens, after.window_tokens
            ),
        };
    }
    if before_plans != after_plans {
        return format!("{agent_label} updated the session plan.");
    }
    format!("{agent_label} completed /{command_name}.")
}

fn first_nonempty_line(text: &str, max_bytes: usize) -> String {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .unwrap_or_else(|| text.trim());
    bounded(line, max_bytes)
}

fn content_id<'a>(part: &'a Value, key: &str) -> Option<&'a str> {
    part[key]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 512 && !id.chars().any(char::is_control))
}

const MAX_LOCAL_IMAGE_BYTES: u64 = 16 * 1024 * 1024;

enum NativeMediaSource {
    Base64(String),
    LocalFile(std::path::PathBuf),
}

struct NativeMedia {
    source: NativeMediaSource,
    expected_kind: Option<AttachmentKind>,
    mime: Option<String>,
}

impl NativeMedia {
    fn fields(content: &Value) -> Option<(&str, Option<AttachmentKind>, Option<&str>)> {
        let (data, kind, mime) = match content["type"].as_str()? {
            "image" => (
                &content["data"],
                Some(AttachmentKind::Image),
                &content["mimeType"],
            ),
            "audio" => (
                &content["data"],
                Some(AttachmentKind::Audio),
                &content["mimeType"],
            ),
            "resource" => (
                &content["resource"]["blob"],
                None,
                &content["resource"]["mimeType"],
            ),
            _ => return None,
        };
        Some((data.as_str()?, kind, mime.as_str()))
    }

    fn encoded_size(content: &Value) -> Option<usize> {
        Some(Self::fields(content)?.0.len())
    }

    fn from_content(content: &Value) -> Option<Self> {
        let (data, expected_kind, mime) = Self::fields(content)?;
        (!data.is_empty() && data.len() <= MEDIA_BASE64_BYTES).then(|| Self {
            source: NativeMediaSource::Base64(data.to_owned()),
            expected_kind,
            mime: mime.filter(|mime| mime.len() <= 128).map(str::to_owned),
        })
    }

    fn from_local_image_path(path: std::path::PathBuf) -> Self {
        Self {
            source: NativeMediaSource::LocalFile(path),
            expected_kind: Some(AttachmentKind::Image),
            mime: None,
        }
    }

    async fn prepare(self) -> Result<Option<PreparedMedia>, AppError> {
        crate::session::manager::media::MEDIA_WORKERS
            .run(move || {
                let (label, bytes) = match self.source {
                    NativeMediaSource::Base64(data) => {
                        ("Agent attachment".to_owned(), STANDARD.decode(data).ok()?)
                    }
                    NativeMediaSource::LocalFile(path) => {
                        let meta = std::fs::metadata(&path).ok()?;
                        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_LOCAL_IMAGE_BYTES
                        {
                            return None;
                        }
                        let name = path
                            .file_name()
                            .and_then(|value| value.to_str())
                            .filter(|value| !value.is_empty())
                            .unwrap_or("generated_image")
                            .to_owned();
                        (name, std::fs::read(&path).ok()?)
                    }
                };
                let prepared = agena_runtime_tools::media_input::from_bytes(
                    &label,
                    bytes,
                    self.mime.as_deref(),
                )
                .ok()?;
                self.expected_kind
                    .is_none_or(|kind| kind == prepared.kind)
                    .then_some(prepared)
            })
            .await
            .map_err(|error| AppError::Internal(error.to_string()))
    }
}

fn normalize_local_image_candidate(raw: &str) -> Option<std::path::PathBuf> {
    let trimmed = raw
        .trim()
        .trim_matches(|ch: char| matches!(ch, '"' | '\'' | '`'))
        .trim_end_matches(['.', ',', ';', ')', ']', '}']);
    let path_str = trimmed.strip_prefix("file://").unwrap_or(trimmed).trim();
    if path_str.is_empty() || path_str.len() > 2048 || path_str.chars().any(char::is_control) {
        return None;
    }
    let path = std::path::PathBuf::from(path_str);
    if !path.is_absolute() {
        return None;
    }
    let ext = path
        .extension()
        .and_then(|value| value.to_str())
        .map(str::to_ascii_lowercase)?;
    matches!(
        ext.as_str(),
        "png" | "jpg" | "jpeg" | "webp" | "gif" | "avif"
    )
    .then_some(path)
}

fn extract_generated_image_paths(
    tool_name: Option<&str>,
    input: &Value,
    output: &Value,
    text: &str,
) -> Vec<std::path::PathBuf> {
    let is_image_gen = tool_name.is_some_and(|name| {
        matches!(
            name.to_ascii_lowercase().as_str(),
            "generate_image" | "image_gen" | "create_image"
        )
    });
    if !is_image_gen {
        return Vec::new();
    }
    let mut paths = Vec::new();
    let mut push_candidate = |raw: &str| {
        if paths.len() >= 4 {
            return;
        }
        if let Some(path) = normalize_local_image_candidate(raw)
            && !paths.contains(&path)
        {
            paths.push(path);
        }
    };

    if let Some(map) = output.as_object() {
        for key in [
            "image_path",
            "image_uri",
            "imagePath",
            "imageUri",
            "path",
            "file_path",
            "output_path",
            "saved_path",
            "uri",
        ] {
            if let Some(value) = map.get(key).and_then(Value::as_str) {
                push_candidate(value);
            }
        }
        if let Some(images) = map.get("images").and_then(Value::as_array) {
            for item in images {
                if let Some(value) = item.as_str() {
                    push_candidate(value);
                } else if let Some(obj) = item.as_object() {
                    for key in ["path", "image_path", "image_uri", "uri"] {
                        if let Some(value) = obj.get(key).and_then(Value::as_str) {
                            push_candidate(value);
                        }
                    }
                }
            }
        }
    }

    if let Some(locations) = input["locations"].as_array() {
        for loc in locations {
            if let Some(path) = loc["path"].as_str() {
                push_candidate(path);
            }
        }
    }

    for line in text.lines() {
        let trimmed = line.trim();
        let lower = trimmed.to_ascii_lowercase();
        for marker in ["saved at ", "saved to ", "image_uri: ", "image_path: "] {
            if let Some(pos) = lower.find(marker) {
                let rest = &trimmed[pos + marker.len()..];
                let candidate = rest
                    .split_whitespace()
                    .next()
                    .filter(|token| !token.is_empty())
                    .unwrap_or(rest);
                push_candidate(candidate);
            }
        }
    }

    paths
}

fn link_referenced_subagent_sessions(
    native: &NativeToolBody,
    details: &agena_domain::ExternalAgentDetails,
    content: &mut Vec<Value>,
) {
    if details.subagents.is_empty() {
        return;
    }
    let tool_name = native.input["name"]
        .as_str()
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !matches!(
        tool_name.as_str(),
        "invoke_subagent" | "manage_subagents" | "send_message"
    ) {
        return;
    }

    let mut existing_ids: BTreeSet<String> = content
        .iter()
        .filter(|item| item["type"] == "session")
        .filter_map(|item| item["session_id"].as_str().map(str::to_owned))
        .collect();

    let mut candidate_tokens: Vec<String> = Vec::new();
    let collect_str = |tokens: &mut Vec<String>, value: Option<&Value>| {
        if let Some(s) = value
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            tokens.push(s.to_owned());
        }
    };
    let collect_str_array = |tokens: &mut Vec<String>, value: Option<&Value>| {
        if let Some(arr) = value.and_then(Value::as_array) {
            for item in arr {
                if let Some(s) = item.as_str().map(str::trim).filter(|s| !s.is_empty()) {
                    tokens.push(s.to_owned());
                } else if let Some(obj) = item.as_object() {
                    for key in ["id", "session_id", "interaction_id", "conversation_id"] {
                        if let Some(s) = obj
                            .get(key)
                            .and_then(Value::as_str)
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                        {
                            tokens.push(s.to_owned());
                        }
                    }
                }
            }
        }
    };

    if let Some(raw_input) = native.input["raw_input"].as_object() {
        for key in [
            "recipient",
            "session_id",
            "interaction_id",
            "conversation_id",
            "subagent_id",
        ] {
            collect_str(&mut candidate_tokens, raw_input.get(key));
        }
        for key in ["interaction_ids", "conversation_ids", "session_ids"] {
            collect_str_array(&mut candidate_tokens, raw_input.get(key));
        }
    }
    if let Some(output_obj) = native.output.as_object() {
        for key in ["session_id", "interaction_id", "conversation_id", "id"] {
            collect_str(&mut candidate_tokens, output_obj.get(key));
        }
        for key in [
            "subagents",
            "sessions",
            "interaction_ids",
            "conversation_ids",
        ] {
            collect_str_array(&mut candidate_tokens, output_obj.get(key));
        }
    }

    for token in candidate_tokens {
        if content.len() >= MAX_CONTENT_ITEMS {
            break;
        }
        let matched = details
            .subagents
            .get(&token)
            .map(|sub| (token.as_str(), sub))
            .or_else(|| {
                let stripped = token.trim_start_matches('@');
                details
                    .subagents
                    .iter()
                    .find(|(_, sub)| {
                        sub.title.as_deref().is_some_and(|title| {
                            title.eq_ignore_ascii_case(&token)
                                || title.trim_start_matches('@').eq_ignore_ascii_case(stripped)
                        })
                    })
                    .map(|(id, sub)| (id.as_str(), sub))
            });
        let Some((native_id, subagent)) = matched else {
            continue;
        };
        let Some(agena_id) = subagent.agena_session_id else {
            continue;
        };
        if !existing_ids.insert(native_id.to_owned()) {
            continue;
        }
        let mut item = json!({
            "type": "session",
            "session_id": native_id,
            "agena_session_id": agena_id,
        });
        if let Some(title) = subagent.title.as_deref() {
            item["title"] = json!(title);
        }
        content.push(item);
    }
}

async fn materialize_media_for_session(
    turn: &ExternalTurn,
    target_session: SessionId,
    audience_media: Vec<NativeMedia>,
) -> Result<(Vec<AttachmentItem>, Vec<PreparedBlob>), AppError> {
    let mut attachments = Vec::new();
    let mut blobs = Vec::new();
    for media in audience_media {
        let Some(prepared) = media.prepare().await? else {
            continue;
        };
        let blob = turn
            .manager
            .prepare_immutable_blob(RequestId::new(), target_session, &prepared.bytes)
            .await?;
        attachments.push(agent_attachment(
            turn.agent.clone(),
            &prepared,
            blob.descriptor().id,
        )?);
        blobs.push(blob);
    }
    Ok((attachments, blobs))
}

fn agent_attachment(
    agent: ExternalAgent,
    prepared: &PreparedMedia,
    blob: agena_domain::BlobId,
) -> Result<AttachmentItem, AppError> {
    let mut attachment = prepared.attachment(None);
    if attachment
        .filename
        .as_deref()
        .is_none_or(|name| name.is_empty() || name == "Agent attachment")
    {
        match attachment.mime.as_str() {
            "image/png" => attachment.filename = Some("Agent attachment.png".into()),
            "image/jpeg" => attachment.filename = Some("Agent attachment.jpg".into()),
            "image/webp" => attachment.filename = Some("Agent attachment.webp".into()),
            "audio/wav" => attachment.filename = Some("Agent attachment.wav".into()),
            _ => {}
        }
    }
    bind_agent_attachment(agent, &mut attachment, blob)?;
    Ok(attachment)
}

pub(super) fn bind_agent_attachment(
    agent: ExternalAgent,
    attachment: &mut AttachmentItem,
    blob: agena_domain::BlobId,
) -> Result<(), AppError> {
    attachment.source = AttachmentSource::Base64 {
        data: String::new(),
    };
    let binding = MediaBinding {
        version: 1,
        model: agent.run_identity(),
        route: format!("acp:{}", agent.id()),
        blob,
        attachment: attachment.clone(),
    };
    attachment.source = AttachmentSource::Url {
        url: uri(&binding).map_err(kernel_error)?,
    };
    Ok(())
}

async fn publish_media_reply(turn: &ExternalTurn, media: NativeMedia) -> Result<(), AppError> {
    publish_media_reply_to(turn, turn.control.session, &turn.round, media).await
}

async fn publish_media_reply_to(
    turn: &ExternalTurn,
    target_session: SessionId,
    round: &RoundHandle,
    media: NativeMedia,
) -> Result<(), AppError> {
    let (attachments, blobs) =
        materialize_media_for_session(turn, target_session, vec![media]).await?;
    if attachments.is_empty() {
        return Ok(());
    }
    let command = RequestId::new();
    let call = ToolStart {
        call_id: format!("acp-attachment:{command}"),
        name: format!("{} · Attachment", turn.agent.label()),
        input: json!({"agent":turn.agent}),
    };
    let handle = persist(|| round.begin_provider_tool(command, call.clone()))
        .await
        .map_err(kernel_error)?
        .value;
    let outcome = ToolResult {
        phase: ToolPhase::Succeeded,
        value: json!({"raw_output":RawOutput{ attachments, ..Default::default() }}),
    };
    let command = RequestId::new();
    persist(|| handle.complete_with_blobs(command, outcome.clone(), &blobs))
        .await
        .map_err(kernel_error)?;
    Ok(())
}

fn native_tool_title(update: &Value) -> Option<&str> {
    update["title"]
        .as_str()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .or_else(|| {
            update
                .pointer("/rawInput/toolSummary")
                .or_else(|| update.pointer("/args/toolSummary"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|summary| !summary.is_empty())
        })
        .or_else(|| {
            extract_acp_tool_name(update)
                .map(str::trim)
                .filter(|name| !name.is_empty())
        })
}

fn bounded_json_value(value: &Value) -> Value {
    if serde_json::to_vec(value).is_ok_and(|encoded| encoded.len() <= TOOL_OUTPUT_BYTES) {
        return value.clone();
    }
    json!({"truncated":true})
}

fn bounded(text: &str, max: usize) -> String {
    truncate_utf8_prefix(text, max)
        .text
        .chars()
        .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\r' | '\t'))
        .collect()
}

fn resource_label(content: &Value) -> String {
    let name = content["name"]
        .as_str()
        .or_else(|| content["title"].as_str())
        .unwrap_or("Resource");
    let uri = content["uri"].as_str().unwrap_or_default();
    format!("{}: {}", bounded(name, 512), bounded(uri, 2048))
}

#[cfg(test)]
mod tests {
    use super::*;
    use agena_domain::{
        ExternalAgentOptionKind, ExternalAgentOptionType, ExternalAgentOptionValue,
    };

    #[test]
    fn external_agent_notice_part_maps_severity_and_multiline_detail() {
        let notice = ExternalAgentNotice {
            severity: "warning".into(),
            title: "Context nearing limit".into(),
            description: Some("First summary line\nSecond detail line".into()),
            session_id: Some("child-1".into()),
        };
        let part = build_external_agent_notice_part("Antigravity", Some("Worker"), &notice);
        assert_eq!(part.kind, "external_agent_warning");
        assert_eq!(
            part.title.as_deref(),
            Some("Worker · Context nearing limit")
        );
        assert_eq!(part.summary, "First summary line");
        assert_eq!(
            part.detail.as_deref(),
            Some("First summary line\nSecond detail line")
        );

        let error_notice = ExternalAgentNotice {
            severity: "error".into(),
            title: "Command failed".into(),
            description: None,
            session_id: None,
        };
        let err_part = build_external_agent_notice_part("Antigravity", None, &error_notice);
        assert_eq!(err_part.kind, "external_agent_error");
        assert_eq!(err_part.title.as_deref(), Some("Antigravity"));
        assert_eq!(err_part.summary, "Command failed");
        assert_eq!(err_part.detail, None);
    }

    #[test]
    fn external_agent_compaction_content_includes_checkpoint_and_error_detail() {
        let completed = ExternalAgentCompaction {
            id: "cmp-1".into(),
            status: "completed".into(),
            summary: "Compacted earlier discussion.".into(),
            error: None,
        };
        let before = ExternalAgentContextUsage {
            used_tokens: 48_000,
            window_tokens: 200_000,
        };
        let after = ExternalAgentContextUsage {
            used_tokens: 12_000,
            window_tokens: 200_000,
        };
        let content = build_external_agent_compaction_content(
            "antigravity",
            "Antigravity",
            &completed,
            Some(&before),
            Some(&after),
        );
        assert_eq!(content.outcome.as_deref(), Some("compacted"));
        assert_eq!(
            content.summary.as_deref(),
            Some("Compacted earlier discussion.")
        );
        assert_eq!(
            content.checkpoint,
            Some(json!({"before_tokens": 48_000, "after_tokens": 12_000}))
        );
        assert_eq!(content.extra.get("run_kind"), Some(&json!("compaction")));
        assert_eq!(
            content.extra.get("external_agent"),
            Some(&json!("antigravity"))
        );

        let failed = ExternalAgentCompaction {
            id: "cmp-2".into(),
            status: "failed".into(),
            summary: String::new(),
            error: Some("Upstream context lock busy".into()),
        };
        let failed_content = build_external_agent_compaction_content(
            "antigravity",
            "Antigravity",
            &failed,
            None,
            None,
        );
        assert_eq!(failed_content.outcome.as_deref(), Some("failed"));
        assert_eq!(
            failed_content.summary.as_deref(),
            Some("Upstream context lock busy")
        );
        assert_eq!(
            failed_content.detail.as_deref(),
            Some("Upstream context lock busy")
        );
    }

    #[test]
    fn silent_command_summary_prefers_changed_options_then_context_then_fallback() {
        let make_option = |current: &str| ExternalAgentOption {
            id: "mode".into(),
            kind: ExternalAgentOptionKind::Mode,
            name: "Mode".into(),
            description: None,
            category: None,
            value_type: ExternalAgentOptionType::Select,
            legacy_mode: false,
            legacy_model: false,
            current_value: current.into(),
            choices: vec![
                ExternalAgentOptionValue {
                    value: "ask".into(),
                    name: "Ask".into(),
                    description: None,
                    group: None,
                },
                ExternalAgentOptionValue {
                    value: "plan".into(),
                    name: "Plan".into(),
                    description: None,
                    group: None,
                },
            ],
        };
        let before_opts = vec![make_option("ask")];
        let after_opts = vec![make_option("plan")];
        let empty_plans = BTreeMap::new();
        assert_eq!(
            silent_command_summary(
                "Antigravity",
                "plan",
                &before_opts,
                &after_opts,
                None,
                None,
                &empty_plans,
                &empty_plans,
            ),
            "Mode: Plan"
        );

        let before_ctx = ExternalAgentContextUsage {
            used_tokens: 30_000,
            window_tokens: 200_000,
        };
        let after_ctx = ExternalAgentContextUsage {
            used_tokens: 10_000,
            window_tokens: 200_000,
        };
        assert_eq!(
            silent_command_summary(
                "Antigravity",
                "trim",
                &before_opts,
                &before_opts,
                Some(&before_ctx),
                Some(&after_ctx),
                &empty_plans,
                &empty_plans,
            ),
            "Context updated: 30000 → 10000 / 200000 tokens."
        );

        assert_eq!(
            silent_command_summary(
                "Antigravity",
                "review",
                &before_opts,
                &before_opts,
                Some(&before_ctx),
                Some(&before_ctx),
                &empty_plans,
                &empty_plans,
            ),
            "Antigravity completed /review."
        );
    }

    #[test]
    fn silent_compaction_omits_checkpoint_when_usage_did_not_decrease() {
        let before = ExternalAgentContextUsage {
            used_tokens: 9_767,
            window_tokens: 1_048_576,
        };
        // Antigravity's `usage_update` during `/compact` reports the
        // compaction request's own token usage, which exceeds `before`.
        let inflated = ExternalAgentContextUsage {
            used_tokens: 10_912,
            window_tokens: 1_048_576,
        };
        let content = build_silent_external_agent_compaction_content(
            "antigravity",
            "Antigravity",
            "compact",
            Some(&before),
            Some(&inflated),
        );
        assert_eq!(content.outcome.as_deref(), Some("compacted"));
        assert!(content.checkpoint.is_none());
        assert_eq!(
            content.summary.as_deref(),
            Some("Antigravity compacted the conversation context.")
        );

        let reduced = ExternalAgentContextUsage {
            used_tokens: 3_200,
            window_tokens: 1_048_576,
        };
        let reduced_content = build_silent_external_agent_compaction_content(
            "antigravity",
            "Antigravity",
            "compact",
            Some(&before),
            Some(&reduced),
        );
        assert!(reduced_content.summary.is_none());
        assert_eq!(
            reduced_content.checkpoint,
            Some(json!({"before_tokens": 9_767, "after_tokens": 3_200}))
        );
    }

    #[test]
    fn post_compaction_context_reset_clears_stale_or_inflated_usage_only() {
        let before = ExternalAgentContextUsage {
            used_tokens: 9_767,
            window_tokens: 1_048_576,
        };
        let inflated = ExternalAgentContextUsage {
            used_tokens: 10_912,
            window_tokens: 1_048_576,
        };
        let reduced = ExternalAgentContextUsage {
            used_tokens: 3_200,
            window_tokens: 1_048_576,
        };
        let zero = ExternalAgentContextUsage {
            used_tokens: 0,
            window_tokens: 1_048_576,
        };

        assert_eq!(
            post_compaction_context_reset(Some(before), Some(inflated)),
            Some(zero)
        );
        assert_eq!(
            post_compaction_context_reset(Some(before), Some(before)),
            Some(zero)
        );
        assert_eq!(
            post_compaction_context_reset(None, Some(inflated)),
            Some(zero)
        );
        assert_eq!(
            post_compaction_context_reset(Some(before), Some(reduced)),
            None
        );
        assert_eq!(
            post_compaction_context_reset(Some(before), Some(zero)),
            None
        );
        assert_eq!(post_compaction_context_reset(Some(before), None), None);
    }

    #[test]
    fn terminal_compaction_status_recognizes_aliases() {
        assert!(is_terminal_compaction_status("done"));
        assert!(is_terminal_compaction_status("complete"));
        assert!(is_terminal_compaction_status("finished"));
        assert!(is_terminal_compaction_status("skipped"));
        assert!(!is_terminal_compaction_status("in_progress"));
        assert!(!is_terminal_compaction_status("started"));
    }

    #[test]
    fn extract_generated_image_paths_reads_output_locations_and_saved_at_text() {
        let input = json!({
            "name": "generate_image",
            "locations": [{"path": "/tmp/from_loc.webp", "line": null}]
        });
        let output = json!({
            "image_uri": "file:///tmp/from_output.png"
        });
        let text = "Generated image is saved at /tmp/from_text.jpg.";
        let paths = extract_generated_image_paths(Some("generate_image"), &input, &output, text);
        assert_eq!(
            paths,
            vec![
                std::path::PathBuf::from("/tmp/from_output.png"),
                std::path::PathBuf::from("/tmp/from_loc.webp"),
                std::path::PathBuf::from("/tmp/from_text.jpg"),
            ]
        );
        // Non-image-gen tools should not extract local paths as media.
        assert!(extract_generated_image_paths(Some("read_file"), &input, &output, text).is_empty());
    }

    #[test]
    fn link_referenced_subagent_sessions_resolves_recipient_and_id_lists() {
        let mut details = agena_domain::ExternalAgentDetails::default();
        details.subagents.insert(
            "native-sub-1".into(),
            agena_domain::ExternalAgentSubagent {
                agena_session_id: Some(108),
                title: Some("@researcher".into()),
                state: Some("running".into()),
                ..Default::default()
            },
        );
        let native = NativeToolBody {
            label: "Antigravity".into(),
            title: "Antigravity · send_message".into(),
            input: json!({
                "name": "send_message",
                "raw_input": {
                    "recipient": "researcher",
                    "message": "Check tests"
                }
            }),
            output: Value::Null,
            text: String::new(),
            text_truncated: false,
            last_was_text: false,
            items: Vec::new(),
            media: Vec::new(),
            diff_remaining: TOOL_DIFF_BYTES,
            media_remaining: MEDIA_BASE64_BYTES,
        };
        let mut content = Vec::new();
        link_referenced_subagent_sessions(&native, &details, &mut content);
        assert_eq!(content.len(), 1);
        assert_eq!(content[0]["type"], "session");
        assert_eq!(content[0]["session_id"], "native-sub-1");
        assert_eq!(content[0]["agena_session_id"], 108);
        assert_eq!(content[0]["title"], "@researcher");
    }
}

fn external_native_tool_key(
    agent_id: &str,
    tool_title: &str,
) -> Option<agena_plugin_host::ToolKey> {
    let sanitize = |raw: &str, fallback: &str| -> String {
        let mut out = String::new();
        let mut last_sep = true;
        for ch in raw.chars() {
            if ch.is_ascii_alphanumeric() {
                out.push(ch.to_ascii_lowercase());
                last_sep = false;
            } else if matches!(ch, '_' | '-' | '.' | ' ' | '/' | ':') && !last_sep {
                out.push('_');
                last_sep = true;
            }
        }
        let trimmed = out.trim_matches('_').to_owned();
        if trimmed.is_empty() {
            fallback.to_owned()
        } else {
            trimmed.chars().take(64).collect()
        }
    };
    let plugin = agena_plugin_host::PluginKey::new("acp", sanitize(agent_id, "external")).ok()?;
    agena_plugin_host::ToolKey::new(plugin, sanitize(tool_title, "tool")).ok()
}

async fn notify_external_native_tool_hooks(
    turn: &ExternalTurn,
    tool_title: &str,
    raw_input: Value,
    raw_output: &agena_domain::RawOutput,
    phase: ToolPhase,
) {
    // Injected Agena MCP tools already run full tool.before/tool.after/tool.failure
    // hooks inside ToolExecutor; never double-fire them here.
    if super::is_injected_agena_mcp_tool_name(tool_title)
        || (tool_title.eq_ignore_ascii_case("call_mcp_tool")
            && super::extract_call_mcp_tool_agena_function_from_args(&raw_input).is_some())
    {
        return;
    }
    let plugins = turn.executor.plugin_manager();
    match phase {
        ToolPhase::Succeeded => {
            if !plugins.has_subscription(agena_plugin_host::HookSubscription::TOOL_AFTER) {
                return;
            }
            let Some(tool_key) = external_native_tool_key(turn.agent.id(), tool_title) else {
                return;
            };
            let mut metadata = std::collections::BTreeMap::new();
            metadata.insert("external_agent".into(), turn.agent.id().to_owned());
            metadata.insert("external_native_tool".into(), "true".into());
            let output_text = raw_output
                .payload
                .as_ref()
                .map(|payload| payload.to_string())
                .unwrap_or_default();
            let _ = plugins
                .dispatch_tool_after(
                    agena_plugin_host::ToolAfterInput {
                        tool: tool_key,
                        session_id: turn.control.session.get(),
                        call_id: 0,
                        workspace_root: turn
                            .executor
                            .workspace_root()
                            .to_string_lossy()
                            .into_owned(),
                        title: tool_title.to_owned(),
                        summary: format!("{} tool completed", turn.agent.label()),
                        output_text,
                        payload: raw_output.payload.clone(),
                        metadata,
                    },
                    Some(turn.control.cancel.clone()),
                )
                .await;
        }
        ToolPhase::Failed => {
            if !plugins.has_subscription(agena_plugin_host::HookSubscription::TOOL_FAILURE) {
                return;
            }
            let Some(tool_key) = external_native_tool_key(turn.agent.id(), tool_title) else {
                return;
            };
            let failure = agena_failure::Failure::new(
                agena_failure::FailureCode::new("external_agent.tool_failed"),
                agena_failure::FailureCategory::DependencyUnavailable,
                agena_failure::FailureResponsibility::Dependency,
                agena_failure::RetryDirective::Never,
                agena_failure::RecoveryDirective::None,
                agena_failure::FailureImpact::OperationFailed,
                agena_failure::UserPresentation::validated_with_context(
                    "external_agent.tool_failed",
                    format!("{} tool `{tool_title}` failed.", turn.agent.label()),
                ),
            );
            plugins
                .broadcast_tool_failure(agena_plugin_host::ToolFailureInput {
                    tool: tool_key,
                    session_id: turn.control.session.get(),
                    call_id: 0,
                    workspace_root: turn
                        .executor
                        .workspace_root()
                        .to_string_lossy()
                        .into_owned(),
                    input: raw_input,
                    failure: (&failure).into(),
                })
                .await;
        }
        _ => {}
    }
}

#[cfg(test)]
mod external_hook_tests {
    use super::*;

    #[test]
    fn external_native_tool_key_sanitizes_agent_and_tool_names() {
        let agy_key = external_native_tool_key("antigravity", "run_command").unwrap();
        assert_eq!(agy_key.plugin().namespace(), "acp");
        assert_eq!(agy_key.plugin().name(), "antigravity");
        assert_eq!(agy_key.name(), "run_command");

        let claude_key = external_native_tool_key("claude-code", "Bash: git status").unwrap();
        assert_eq!(claude_key.plugin().namespace(), "acp");
        assert_eq!(claude_key.plugin().name(), "claude_code");
        assert_eq!(claude_key.name(), "bash_git_status");

        let empty_key = external_native_tool_key("!!!", "///").unwrap();
        assert_eq!(empty_key.plugin().name(), "external");
        assert_eq!(empty_key.name(), "tool");
    }
}
