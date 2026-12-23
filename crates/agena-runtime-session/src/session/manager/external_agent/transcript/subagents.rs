use std::collections::{BTreeMap, BTreeSet};

use agena_domain::{
    AgentStatus, ComposerDocument, ComposerNode, ExternalAgentNotice, ExternalAgentSubagent,
    SessionRelationKind,
};
use agena_storage::kernel::{
    AgentExecutionLimits, AttemptGeneration, AttemptHandle, ExecutionPhase, RoundHandle,
    SessionAgentConfiguration, SessionConfiguration, SessionConfigurationChange, TextOutput,
    ToolHandle, ToolPhase, ToolStart,
};
use serde_json::Value;

use super::super::ExternalTurn;
use super::{
    NativeMedia, NativeTool, NativeToolBody, TITLE_BYTES, TOOL_OUTPUT_BYTES, bounded,
    build_external_agent_notice_part, extract_acp_tool_name, is_injected_agena_mcp_tool_name,
    native_tool_title, publish_media_reply_to, resource_label,
};
use crate::session::manager::{
    AppError, ExecutionId, RequestId, SessionId,
    external_agent::{ExternalAgentState, kernel_error},
    persist, read_with_busy_retry,
    results::append_text_chunks,
};

#[derive(Default)]
pub(super) struct ChildMirrors {
    mirrors: BTreeMap<String, ChildMirror>,
}

struct ChildMirror {
    session_id: SessionId,
    title: String,
    agent_config: SessionAgentConfiguration,
    active_run: Option<ChildMirrorRun>,
    pending_user_prompt: String,
    emitted_notices: BTreeSet<(String, String, Option<String>)>,
}

pub(in crate::session::manager::external_agent) struct ChildMcpToolTarget {
    pub(in crate::session::manager::external_agent) session_id: SessionId,
    pub(in crate::session::manager::external_agent) execution_id: ExecutionId,
    pub(in crate::session::manager::external_agent) generation: AttemptGeneration,
    pub(in crate::session::manager::external_agent) tool: ToolHandle,
}

struct ChildMirrorRun {
    execution_id: ExecutionId,
    generation: AttemptGeneration,
    attempt: AttemptHandle,
    round: RoundHandle,
    output: Option<(bool, TextOutput)>,
    tools: BTreeMap<String, Option<NativeTool>>,
}

impl ChildMirrors {
    pub(super) fn session_id_for(&self, native_id: &str) -> Option<SessionId> {
        self.mirrors.get(native_id).map(|mirror| mirror.session_id)
    }

    /// Ensures a native ACP subagent has a mirrored ACP-scoped child session in
    /// the kernel. Returns `(Some(child_session_id), state_changed)`.
    pub(super) async fn ensure_session(
        &mut self,
        turn: &ExternalTurn,
        root: &str,
        native_id: &str,
        state: &mut ExternalAgentState,
    ) -> Result<(Option<SessionId>, bool), AppError> {
        let mut visiting = BTreeSet::new();
        self.ensure_session_inner(turn, root, native_id, state, &mut visiting)
            .await
    }

    async fn ensure_session_inner(
        &mut self,
        turn: &ExternalTurn,
        root: &str,
        native_id: &str,
        state: &mut ExternalAgentState,
        visiting: &mut BTreeSet<String>,
    ) -> Result<(Option<SessionId>, bool), AppError> {
        if native_id == root || !visiting.insert(native_id.to_owned()) {
            return Ok((None, false));
        }
        let Some(child) = state.details.subagents.get(native_id).cloned() else {
            return Ok((None, false));
        };
        if let Some(mirror) = self.mirrors.get(native_id) {
            return Ok((Some(mirror.session_id), false));
        }
        if let Some(existing_id) = child.agena_session_id
            && let Ok(sid) = SessionId::try_from(existing_id)
            && let Ok(config) = turn.manager.kernel().reader.configuration(sid).await
        {
            let title = turn
                .manager
                .kernel()
                .reader
                .metadata(sid)
                .await
                .map(|meta| meta.title.clone())
                .unwrap_or_else(|_| subagent_display_name(native_id, &child));
            let agent_config = config
                .agent
                .clone()
                .unwrap_or_else(|| build_agent_config(native_id, &child, unix_now_ms()));
            self.mirrors.insert(
                native_id.to_owned(),
                ChildMirror {
                    session_id: sid,
                    title,
                    agent_config,
                    active_run: None,
                    pending_user_prompt: String::new(),
                    emitted_notices: BTreeSet::new(),
                },
            );
            return Ok((Some(sid), false));
        }

        let parent_session_id = if child.parent_id != root
            && child.parent_id != native_id
            && !visiting.contains(&child.parent_id)
            && state.details.subagents.contains_key(&child.parent_id)
        {
            Box::pin(self.ensure_session_inner(turn, root, &child.parent_id, state, visiting))
                .await?
                .0
                .unwrap_or(turn.control.session)
        } else {
            turn.control.session
        };

        let parent_meta = read_with_busy_retry(parent_session_id, "acp_subagent_parent", || {
            turn.manager.kernel().reader.metadata(parent_session_id)
        })
        .await?;

        let now_ms = unix_now_ms();
        let name = subagent_display_name(native_id, &child);
        let mut agent_config = build_agent_config(native_id, &child, now_ms);
        // Mirrored ACP subagent sessions are persisted with both
        // `SessionRelationKind::Subagent` and `external_agent: Some(...)` so
        // prompt submission, execution, and lifecycle status APIs enforce
        // read-only mirror semantics (`continue_conversation: false`).
        let mut configuration = SessionConfiguration {
            parent_session_id: Some(parent_session_id),
            relation_kind: SessionRelationKind::Subagent,
            external_agent: Some(turn.agent.clone()),
            external_agent_mirrored: true,
            agent: Some(agent_config.clone()),
            ..Default::default()
        };
        let create_attempt = |configuration: SessionConfiguration| {
            let command = RequestId::new();
            let name = name.clone();
            let workspace_id = parent_meta.workspace_id;
            async move {
                persist(|| async {
                    match workspace_id {
                        Some(workspace_id) => {
                            turn.manager
                                .kernel()
                                .sessions
                                .create_configured(
                                    command,
                                    workspace_id,
                                    name.clone(),
                                    configuration.clone(),
                                )
                                .await
                        }
                        None => {
                            turn.manager
                                .kernel()
                                .sessions
                                .create_global(command, name.clone(), configuration.clone())
                                .await
                        }
                    }
                })
                .await
            }
        };
        let created = match create_attempt(configuration.clone()).await {
            Ok(receipt) => receipt.value,
            Err(error) if error.to_string().contains("UNIQUE constraint failed") => {
                agent_config.name = disambiguated_subagent_identity_name(native_id);
                configuration.agent = Some(agent_config.clone());
                create_attempt(configuration)
                    .await
                    .map_err(kernel_error)?
                    .value
            }
            Err(error) => return Err(kernel_error(error)),
        };

        let child_session_id = created.id;
        if turn.manager.is_acp_scope() {
            turn.manager
                .sync_persisted_acp_session_permissions_preserving_existing(child_session_id)
                .await;
        }
        if let Some(entry) = state.details.subagents.get_mut(native_id) {
            entry.agena_session_id = Some(child_session_id.get());
        }
        self.mirrors.insert(
            native_id.to_owned(),
            ChildMirror {
                session_id: child_session_id,
                title: name,
                agent_config,
                active_run: None,
                pending_user_prompt: String::new(),
                emitted_notices: BTreeSet::new(),
            },
        );
        Ok((Some(child_session_id), true))
    }

    /// Synchronizes child session metadata (title, agent status, failure) and
    /// settles any active mirror run once the subagent enters a terminal state.
    pub(super) async fn sync_metadata(
        &mut self,
        turn: &ExternalTurn,
        root: &str,
        native_id: &str,
        state: &mut ExternalAgentState,
    ) -> Result<bool, AppError> {
        let (Some(_), state_changed) = self.ensure_session(turn, root, native_id, state).await?
        else {
            return Ok(false);
        };
        let Some(child) = state.details.subagents.get(native_id).cloned() else {
            return Ok(state_changed);
        };
        let Some(mirror) = self.mirrors.get_mut(native_id) else {
            return Ok(state_changed);
        };

        let next_name = subagent_display_name(native_id, &child);
        let next_status = map_subagent_status(child.state.as_deref());
        let next_failure = child.error.as_deref().map(subagent_failure);

        if mirror.title != next_name {
            let _ = turn
                .manager
                .rename_session(mirror.session_id.get(), next_name.clone())
                .await;
            mirror.title = next_name.clone();
        }

        let next_agent = reconcile_agent_config(
            &mirror.agent_config,
            next_status,
            next_failure,
            unix_now_ms(),
        );

        if next_agent != mirror.agent_config {
            let command = RequestId::new();
            let change = SessionConfigurationChange {
                agent: Some(Some(next_agent.clone())),
                ..Default::default()
            };
            match persist(|| {
                turn.manager
                    .kernel()
                    .sessions
                    .configure(command, mirror.session_id, change.clone())
            })
            .await
            {
                Ok(_) => {
                    mirror.agent_config = next_agent;
                }
                Err(agena_storage::kernel::KernelError::Conflict(reason)) => {
                    tracing::warn!(
                        session_id = mirror.session_id.get(),
                        native_id,
                        reason = %reason,
                        "skipping conflicting mirrored subagent configuration update"
                    );
                }
                Err(error) => return Err(kernel_error(error)),
            }
        }

        if next_status.is_terminal() {
            let phase = execution_phase_for_status(next_status);
            mirror
                .finish_active_run(
                    turn,
                    &state.details,
                    phase,
                    tool_phase_for_status(next_status),
                )
                .await?;
        }
        Ok(state_changed)
    }

    pub(super) async fn apply_message(
        &mut self,
        turn: &ExternalTurn,
        root: &str,
        native_id: &str,
        update: &Value,
        state: &mut ExternalAgentState,
    ) -> Result<bool, AppError> {
        let (Some(_), state_changed) = self.ensure_session(turn, root, native_id, state).await?
        else {
            return Ok(false);
        };
        let Some(child) = state.details.subagents.get(native_id).cloned() else {
            return Ok(state_changed);
        };
        let Some(mirror) = self.mirrors.get_mut(native_id) else {
            return Ok(state_changed);
        };

        let kind = update["sessionUpdate"].as_str().unwrap_or_default();
        match kind {
            "user_message" | "user_message_chunk" | "session_message" | "session_message_chunk" => {
                let text = extract_content_text(&update["content"]);
                if text.is_empty() {
                    return Ok(state_changed);
                }
                if mirror.active_run.is_some() {
                    mirror
                        .finish_active_run(
                            turn,
                            &state.details,
                            ExecutionPhase::Succeeded,
                            ToolPhase::Succeeded,
                        )
                        .await?;
                }
                if matches!(kind, "user_message" | "session_message") {
                    mirror.pending_user_prompt = text;
                } else {
                    mirror.pending_user_prompt.push_str(&text);
                }
            }
            "agent_message" | "agent_message_chunk" | "agent_thought" | "agent_thought_chunk" => {
                let reasoning = matches!(kind, "agent_thought" | "agent_thought_chunk");
                mirror.ensure_active_run(turn, &child).await?;
                let content = &update["content"];
                if let Some(blocks) = content.as_array() {
                    for block in blocks {
                        mirror.append_content(turn, reasoning, block).await?;
                    }
                } else {
                    mirror.append_content(turn, reasoning, content).await?;
                }
            }
            _ => {}
        }
        Ok(state_changed)
    }

    pub(super) async fn update_tool(
        &mut self,
        turn: &ExternalTurn,
        root: &str,
        native_id: &str,
        update: &Value,
        state: &mut ExternalAgentState,
    ) -> Result<bool, AppError> {
        let Some(id) = update["toolCallId"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 4092)
        else {
            return Ok(false);
        };
        let (Some(_), state_changed) = self.ensure_session(turn, root, native_id, state).await?
        else {
            return Ok(false);
        };
        let Some(child) = state.details.subagents.get(native_id).cloned() else {
            return Ok(state_changed);
        };
        let Some(mirror) = self.mirrors.get_mut(native_id) else {
            return Ok(state_changed);
        };

        mirror.ensure_active_run(turn, &child).await?;
        let target_session = mirror.session_id;
        let run = mirror
            .active_run
            .as_mut()
            .expect("child mirror active run ensured");

        let key = id.to_owned();
        if let Some(Some(tool)) = run.tools.get_mut(&key) {
            tool.native.patch(update);
        } else if !run.tools.contains_key(&key) {
            run.finish_text().await?;
            let name = extract_acp_tool_name(update);
            if name.is_some_and(|name| {
                name.starts_with("mcp__agena__") || is_injected_agena_mcp_tool_name(name)
            }) || crate::session::manager::external_agent::is_injected_agena_mcp_tool_call(
                update,
            ) {
                run.tools.insert(key, None);
                return Ok(state_changed);
            }
            let title = native_tool_title(update).unwrap_or("Tool call");
            let label = turn.agent.label().to_owned();
            let native = NativeToolBody::new(turn.agent.clone(), &label, title, None, update);
            let command = RequestId::new();
            let call = ToolStart {
                call_id: format!("acp:{id}"),
                name: native.title.clone(),
                input: native.input.clone(),
            };
            let handle = persist(|| run.round.begin_provider_tool(command, call.clone()))
                .await
                .map_err(kernel_error)?
                .value;
            run.tools.insert(
                key.clone(),
                Some(NativeTool {
                    handle,
                    native,
                    source: native_id.to_owned(),
                    preview: None,
                }),
            );
        }

        let Some(slot) = run.tools.get_mut(&key) else {
            return Ok(state_changed);
        };
        let phase = crate::session::manager::external_agent::acp_tool_status_phase(
            update["status"].as_str(),
        );
        if let Some(phase) = phase {
            if let Some(tool) = slot.take() {
                tool.finish_for_session(turn, target_session, &state.details, phase, false)
                    .await?;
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
            .any(|field| update.get(field).is_some())
        {
            tool.record_snapshot(turn, &state.details).await?;
        }
        Ok(state_changed)
    }

    pub(super) async fn refresh_terminal(
        &mut self,
        turn: &ExternalTurn,
        native_id: &str,
        terminal_id: &str,
        details: &agena_domain::ExternalAgentDetails,
    ) -> Result<(), AppError> {
        let Some(mirror) = self.mirrors.get_mut(native_id) else {
            return Ok(());
        };
        let Some(run) = mirror.active_run.as_mut() else {
            return Ok(());
        };
        for tool in run.tools.values_mut().flatten().filter(|tool| {
            tool.source == native_id
                && tool
                    .native
                    .items
                    .iter()
                    .any(|item| item["terminal_id"] == terminal_id)
        }) {
            tool.record_snapshot(turn, details).await?;
        }
        Ok(())
    }

    pub(super) async fn emit_notice(
        &mut self,
        turn: &ExternalTurn,
        root: &str,
        native_id: &str,
        notice: &ExternalAgentNotice,
        state: &mut ExternalAgentState,
    ) -> Result<bool, AppError> {
        let (Some(_), state_changed) = self.ensure_session(turn, root, native_id, state).await?
        else {
            return Ok(false);
        };
        let Some(child) = state.details.subagents.get(native_id).cloned() else {
            return Ok(state_changed);
        };
        let Some(mirror) = self.mirrors.get_mut(native_id) else {
            return Ok(state_changed);
        };

        let dedupe_key = (
            notice.severity.clone(),
            notice.title.clone(),
            notice.description.clone(),
        );
        if !mirror.emitted_notices.insert(dedupe_key) {
            return Ok(state_changed);
        }
        mirror.ensure_active_run(turn, &child).await?;
        let run = mirror
            .active_run
            .as_ref()
            .expect("child mirror active run ensured");
        let part = build_external_agent_notice_part(turn.agent.label(), None, notice);
        let encoded = serde_json::to_string(&part)?;
        let command = RequestId::new();
        persist(|| run.attempt.notice(command, encoded.clone()))
            .await
            .map_err(kernel_error)?;
        Ok(state_changed)
    }

    pub(super) async fn begin_mcp_tool(
        &mut self,
        turn: &ExternalTurn,
        root: &str,
        native_id: &str,
        name: String,
        input: Value,
        state: &mut ExternalAgentState,
    ) -> Result<(Option<ChildMcpToolTarget>, bool), AppError> {
        let (Some(_), state_changed) = self.ensure_session(turn, root, native_id, state).await?
        else {
            return Ok((None, false));
        };
        let Some(child) = state.details.subagents.get(native_id).cloned() else {
            return Ok((None, state_changed));
        };
        let Some(mirror) = self.mirrors.get_mut(native_id) else {
            return Ok((None, state_changed));
        };
        mirror.ensure_active_run(turn, &child).await?;
        let session_id = mirror.session_id;
        let run = mirror
            .active_run
            .as_mut()
            .expect("child mirror active run ensured");
        run.finish_text().await?;
        let command = RequestId::new();
        let call = ToolStart {
            call_id: command.to_string(),
            name,
            input,
        };
        let tool = persist(|| run.round.begin_tool(command, call.clone()))
            .await
            .map_err(kernel_error)?
            .value;
        Ok((
            Some(ChildMcpToolTarget {
                session_id,
                execution_id: run.execution_id,
                generation: run.generation,
                tool,
            }),
            state_changed,
        ))
    }

    pub(super) async fn finish_turn(
        &mut self,
        turn: &ExternalTurn,
        state: &ExternalAgentState,
        succeeded: bool,
    ) -> Result<(), AppError> {
        for (native_id, mirror) in &mut self.mirrors {
            let child = state.details.subagents.get(native_id);
            if !mirror.pending_user_prompt.is_empty()
                && mirror.active_run.is_none()
                && let Some(child) = child
            {
                mirror.ensure_active_run(turn, child).await?;
            }
            let status = child
                .and_then(|c| c.state.as_deref())
                .map(|s| map_subagent_status(Some(s)))
                .unwrap_or(if succeeded {
                    AgentStatus::Completed
                } else {
                    AgentStatus::Interrupted
                });
            let (exec_phase, tool_phase) = if !succeeded {
                (ExecutionPhase::Interrupted, ToolPhase::Interrupted)
            } else if status.is_terminal() {
                (
                    execution_phase_for_status(status),
                    tool_phase_for_status(status),
                )
            } else {
                (ExecutionPhase::Succeeded, ToolPhase::Interrupted)
            };
            mirror
                .finish_active_run(turn, &state.details, exec_phase, tool_phase)
                .await?;
            let is_still_background = child
                .is_some_and(|c| matches!(c.state.as_deref(), Some("running" | "requires_action")));
            if !is_still_background && !mirror.agent_config.status.is_terminal() {
                let mut next_agent = mirror.agent_config.clone();
                next_agent.status = if succeeded {
                    AgentStatus::Completed
                } else {
                    AgentStatus::Interrupted
                };
                next_agent.finished_at_ms = Some(unix_now_ms());
                let command = RequestId::new();
                let change = SessionConfigurationChange {
                    agent: Some(Some(next_agent.clone())),
                    ..Default::default()
                };
                let _ = persist(|| {
                    turn.manager.kernel().sessions.configure(
                        command,
                        mirror.session_id,
                        change.clone(),
                    )
                })
                .await;
                mirror.agent_config = next_agent;
            }
        }
        Ok(())
    }
}

impl ChildMirror {
    async fn ensure_active_run(
        &mut self,
        turn: &ExternalTurn,
        child: &ExternalAgentSubagent,
    ) -> Result<(), AppError> {
        if self.active_run.is_some() {
            return Ok(());
        }
        let prompt_text = if !self.pending_user_prompt.trim().is_empty() {
            std::mem::take(&mut self.pending_user_prompt)
        } else if let Some(desc) = child
            .description
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        {
            desc.to_owned()
        } else {
            self.title.clone()
        };
        let document = ComposerDocument(vec![ComposerNode::Text { text: prompt_text }]);
        let send_cmd = RequestId::new();
        let execution = persist(|| {
            turn.manager
                .kernel()
                .sessions
                .send(send_cmd, self.session_id, document.clone())
        })
        .await
        .map_err(kernel_error)?
        .value;

        let claim_cmd = RequestId::new();
        let attempt = persist(|| {
            turn.manager.kernel().executor.claim_next_generation(
                claim_cmd,
                self.session_id,
                execution.id,
                execution.generation,
            )
        })
        .await
        .map_err(kernel_error)?
        .value;

        let round_cmd = RequestId::new();
        let opened = persist(|| attempt.begin_external_agent_round(round_cmd))
            .await
            .map_err(kernel_error)?
            .value;

        self.active_run = Some(ChildMirrorRun {
            execution_id: execution.id,
            generation: execution.generation,
            attempt,
            round: opened.round,
            output: None,
            tools: BTreeMap::new(),
        });
        Ok(())
    }

    async fn append_content(
        &mut self,
        turn: &ExternalTurn,
        reasoning: bool,
        content: &Value,
    ) -> Result<(), AppError> {
        let session_id = self.session_id;
        let Some(run) = self.active_run.as_mut() else {
            return Ok(());
        };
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
                    run.finish_text().await?;
                    return publish_media_reply_to(turn, session_id, &run.round, media).await;
                }
                "[Unsupported ACP attachment]"
            }
            _ => return Ok(()),
        };
        if value.is_empty() {
            return Ok(());
        }
        if !run
            .output
            .as_ref()
            .is_some_and(|(kind, _)| *kind == reasoning)
        {
            run.finish_text().await?;
            let command = RequestId::new();
            let output = persist(|| run.round.begin_text(command, reasoning))
                .await
                .map_err(kernel_error)?
                .value;
            run.output = Some((reasoning, output));
        }
        if let Some((_, output)) = &run.output {
            append_text_chunks(output, value)
                .await
                .map_err(kernel_error)?;
        }
        Ok(())
    }

    async fn finish_active_run(
        &mut self,
        turn: &ExternalTurn,
        details: &agena_domain::ExternalAgentDetails,
        execution_phase: ExecutionPhase,
        tool_phase: ToolPhase,
    ) -> Result<(), AppError> {
        let Some(mut run) = self.active_run.take() else {
            return Ok(());
        };
        run.finish_text().await?;
        for tool in std::mem::take(&mut run.tools).into_values().flatten() {
            tool.finish_for_session(turn, self.session_id, details, tool_phase, false)
                .await?;
        }
        let round_cmd = RequestId::new();
        let round_succeeded = execution_phase == ExecutionPhase::Succeeded;
        persist(|| run.round.finish(round_cmd, None, round_succeeded))
            .await
            .map_err(kernel_error)?;
        let finish_cmd = RequestId::new();
        persist(|| run.attempt.finish(finish_cmd, execution_phase))
            .await
            .map_err(kernel_error)?;
        Ok(())
    }
}

impl ChildMirrorRun {
    async fn finish_text(&mut self) -> Result<(), AppError> {
        if let Some((_, output)) = self.output.take() {
            let command = RequestId::new();
            persist(|| output.finish(command))
                .await
                .map_err(kernel_error)?;
        }
        Ok(())
    }
}

fn subagent_display_name(native_id: &str, child: &ExternalAgentSubagent) -> String {
    let raw = child
        .title
        .as_deref()
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .unwrap_or(native_id);
    bounded(raw, TITLE_BYTES)
}

fn subagent_identity_name(native_id: &str) -> String {
    if native_id.len() > 64 {
        return disambiguated_subagent_identity_name(native_id);
    }
    let mut slug = String::with_capacity(native_id.len());
    for byte in native_id.bytes() {
        let ch = match byte {
            b'a'..=b'z' | b'0'..=b'9' => byte as char,
            b'A'..=b'Z' => (byte + 32) as char,
            _ => '_',
        };
        slug.push(ch);
    }
    let trimmed = slug.trim_matches('_');
    if trimmed.is_empty()
        || matches!(trimmed, "parent" | "self")
        || trimmed.bytes().all(|b| b.is_ascii_digit())
    {
        let mut prefixed = if trimmed.is_empty() {
            "acp_subagent".to_owned()
        } else {
            format!("acp_{trimmed}")
        };
        prefixed.truncate(64);
        prefixed
    } else {
        trimmed.to_owned()
    }
}

fn disambiguated_subagent_identity_name(native_id: &str) -> String {
    use sha2::{Digest, Sha256};

    let mut hash = Sha256::new();
    hash.update(native_id.as_bytes());
    let digest = hex::encode(hash.finalize());
    let suffix = &digest[..8];

    let mut slug = String::with_capacity(55);
    for byte in native_id.bytes() {
        let ch = match byte {
            b'a'..=b'z' | b'0'..=b'9' => byte as char,
            b'A'..=b'Z' => (byte + 32) as char,
            _ => '_',
        };
        if slug.len() < 55 {
            slug.push(ch);
        }
    }
    let trimmed = slug.trim_matches('_');
    if trimmed.is_empty()
        || matches!(trimmed, "parent" | "self")
        || trimmed.bytes().all(|b| b.is_ascii_digit())
    {
        format!("acp_{suffix}")
    } else {
        format!("{trimmed}_{suffix}")
    }
}

fn build_agent_config(
    native_id: &str,
    child: &ExternalAgentSubagent,
    now_ms: i64,
) -> SessionAgentConfiguration {
    let status = map_subagent_status(child.state.as_deref());
    SessionAgentConfiguration {
        origin_message_id: None,
        name: subagent_identity_name(native_id),
        status,
        started_at_ms: Some(now_ms),
        finished_at_ms: status.is_terminal().then_some(now_ms),
        failure: child.error.as_deref().map(subagent_failure),
        limits: AgentExecutionLimits::default(),
        assignment: Default::default(),
    }
}

fn reconcile_agent_config(
    current: &SessionAgentConfiguration,
    next_status: AgentStatus,
    next_failure: Option<agena_failure::Failure>,
    now_ms: i64,
) -> SessionAgentConfiguration {
    let mut next_agent = current.clone();
    if current.status.is_terminal() {
        if !next_status.is_terminal() {
            next_agent.status = AgentStatus::Running;
            next_agent.started_at_ms = Some(now_ms.max(current.started_at_ms.unwrap_or(0) + 1));
            next_agent.finished_at_ms = None;
            next_agent.failure = None;
        } else if next_status != current.status || next_failure != current.failure {
            next_agent.status = next_status;
            next_agent.failure = next_failure;
            if next_agent.finished_at_ms.is_none() {
                next_agent.finished_at_ms = Some(now_ms);
            }
        }
    } else {
        next_agent.status = next_status;
        next_agent.failure = next_failure;
        if next_status.is_terminal() {
            if next_agent.finished_at_ms.is_none() {
                next_agent.finished_at_ms = Some(now_ms);
            }
        } else {
            next_agent.finished_at_ms = None;
        }
    }
    next_agent
}

fn map_subagent_status(state: Option<&str>) -> AgentStatus {
    match state.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("running" | "in_progress" | "requires_action" | "alive" | "subagent_state_alive")
        | None => AgentStatus::Running,
        Some(
            "idle"
            | "completed"
            | "complete"
            | "done"
            | "end_turn"
            | "succeeded"
            | "subagent_state_completed"
            | "subagent_state_idle",
        ) => AgentStatus::Completed,
        Some("failed" | "error" | "subagent_state_failed") => AgentStatus::Failed,
        Some(
            "cancelled"
            | "canceled"
            | "stopped"
            | "aborted"
            | "subagent_state_cancelled"
            | "subagent_state_canceled"
            | "subagent_state_stopped",
        ) => AgentStatus::Cancelled,
        Some("timed_out" | "timeout") => AgentStatus::TimedOut,
        Some("interrupted") => AgentStatus::Interrupted,
        Some(_) => AgentStatus::Running,
    }
}

fn execution_phase_for_status(status: AgentStatus) -> ExecutionPhase {
    match status {
        AgentStatus::Failed => ExecutionPhase::Failed,
        AgentStatus::Cancelled => ExecutionPhase::Cancelled,
        AgentStatus::Interrupted | AgentStatus::TimedOut => ExecutionPhase::Interrupted,
        _ => ExecutionPhase::Succeeded,
    }
}

fn tool_phase_for_status(status: AgentStatus) -> ToolPhase {
    match status {
        AgentStatus::Failed => ToolPhase::Failed,
        AgentStatus::Cancelled => ToolPhase::Cancelled,
        AgentStatus::Interrupted | AgentStatus::TimedOut => ToolPhase::Interrupted,
        _ => ToolPhase::Succeeded,
    }
}

fn subagent_failure(message: &str) -> agena_failure::Failure {
    agena_failure::Failure::new(
        agena_failure::FailureCode::new("external_agent.subagent_failed"),
        agena_failure::FailureCategory::DependencyUnavailable,
        agena_failure::FailureResponsibility::Dependency,
        agena_failure::RetryDirective::Never,
        agena_failure::RecoveryDirective::None,
        agena_failure::FailureImpact::OperationFailed,
        agena_failure::UserPresentation::validated_with_context(
            "external_agent.subagent_failed",
            bounded(message.trim(), 512),
        ),
    )
}

fn unix_now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

fn extract_content_text(content: &Value) -> String {
    if let Some(blocks) = content.as_array() {
        let mut out = String::new();
        for block in blocks {
            let chunk = extract_content_text(block);
            if !chunk.is_empty() {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&chunk);
            }
        }
        return out;
    }
    match content["type"].as_str() {
        Some("text") => content["text"].as_str().unwrap_or_default().to_owned(),
        Some("resource_link") => resource_label(content),
        Some("resource") if content["resource"]["text"].is_string() => {
            let resource = &content["resource"];
            format!(
                "{}\n{}",
                resource_label(resource),
                bounded(
                    resource["text"].as_str().unwrap_or_default(),
                    TOOL_OUTPUT_BYTES
                )
            )
        }
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn base_config(
        status: AgentStatus,
        failure: Option<agena_failure::Failure>,
    ) -> SessionAgentConfiguration {
        SessionAgentConfiguration {
            origin_message_id: None,
            name: "worker".to_owned(),
            status,
            started_at_ms: Some(1_000),
            finished_at_ms: status.is_terminal().then_some(2_000),
            failure,
            limits: AgentExecutionLimits::default(),
            assignment: Default::default(),
        }
    }

    #[test]
    fn reconcile_agent_config_allows_terminal_to_terminal_status_and_failure_updates() {
        let completed = base_config(AgentStatus::Completed, None);
        let err = subagent_failure("late error");
        let failed =
            reconcile_agent_config(&completed, AgentStatus::Failed, Some(err.clone()), 3_000);
        assert_eq!(failed.status, AgentStatus::Failed);
        assert_eq!(failed.failure, Some(err));
        assert_eq!(failed.finished_at_ms, Some(2_000));

        let cancelled = reconcile_agent_config(&completed, AgentStatus::Cancelled, None, 3_500);
        assert_eq!(cancelled.status, AgentStatus::Cancelled);
        assert_eq!(cancelled.failure, None);

        let updated_err = subagent_failure("more specific error");
        let failed_again = reconcile_agent_config(
            &failed,
            AgentStatus::Failed,
            Some(updated_err.clone()),
            4_000,
        );
        assert_eq!(failed_again.status, AgentStatus::Failed);
        assert_eq!(failed_again.failure, Some(updated_err));

        let unchanged = reconcile_agent_config(&completed, AgentStatus::Completed, None, 5_000);
        assert_eq!(unchanged, completed);

        let rewoken = reconcile_agent_config(&failed, AgentStatus::Running, None, 6_000);
        assert_eq!(rewoken.status, AgentStatus::Running);
        assert_eq!(rewoken.finished_at_ms, None);
        assert_eq!(rewoken.failure, None);
        assert_eq!(rewoken.started_at_ms, Some(6_000));
    }

    #[test]
    fn subagent_identity_names_avoid_prefix_truncation_and_punctuation_collisions() {
        let long_a = format!("{}_alpha", "a".repeat(64));
        let long_b = format!("{}_beta", "a".repeat(64));
        let name_a = subagent_identity_name(&long_a);
        let name_b = subagent_identity_name(&long_b);
        assert_ne!(name_a, name_b);
        assert!(name_a.len() <= 64);
        assert!(name_b.len() <= 64);

        let dash = disambiguated_subagent_identity_name("child-1");
        let under = disambiguated_subagent_identity_name("child_1");
        assert_ne!(dash, under);
        assert!(dash.len() <= 64);
        assert!(under.len() <= 64);
    }
}
