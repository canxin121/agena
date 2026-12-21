use std::{
    collections::{BTreeMap, BTreeSet},
    sync::OnceLock,
};

use agena_domain::{
    ActivityPayload, ComposerNode, ContentId, ContentKind, ModelRef, ResourceDelivery, Role,
    text::{MarkerPlacement, truncate_utf8_prefix, truncate_utf8_with_marker},
};
use agena_provider::{
    CompletionInputPart, CompletionInputProviderState, CompletionInputRun,
    CompletionInputToolResultStatus, ModelToolFunction, ProviderCompactionContext,
};
use agena_storage::kernel::{
    ContentStreamView, EntryId, EntryPayload, EventCursor, EventPayload, KernelError, KernelReader,
    PromptTool, PromptView, ProviderRoundPhase, ReadBudget, ReadBudgetSnapshot, ReadLease,
    ReadView, Result, RoundId, SessionId, TextCursor, ToolPhase, modeled_read_bytes,
};
use serde::Serialize;
use serde_json::{Value, json};

use super::json as bounded_json;
use super::replay::{KernelProviderState, restore_replay_text};

pub(in crate::session) mod tool_result;

const MAX_MODEL_BYTES: usize = 32 * 1024 * 1024;
pub(in crate::session) const TOOL_PREVIEW_BYTES: usize = 512 * 1024;
static PROMPT_BUDGET: OnceLock<ReadBudget> = OnceLock::new();

#[cfg(test)]
tokio::task_local! {
    pub(crate) static TEXT_READ_COUNT: (ContentId, std::sync::Arc<std::sync::atomic::AtomicUsize>);
}

/// One request's hydrated model input. The projection's lifetime retains its
/// admission lease, independently of the immutable kernel facts it borrows.
pub struct KernelPrompt {
    facts: ReadView<PromptView>,
    turns: Vec<CompletionInputRun>,
    compaction: Option<ProviderCompactionContext>,
    model: ModelRef,
    _lease: ReadLease,
    _media_leases: Vec<ReadLease>,
}

impl KernelPrompt {
    /// Returns the resolved `ModelRef` used to project this kernel prompt.
    pub fn model(&self) -> &ModelRef {
        &self.model
    }
    pub(crate) fn install(&mut self, request: &mut agena_provider::CompletionRequest) {
        request.turns = std::mem::take(&mut self.turns);
        request.provider_compaction = self.compaction.take();
        request.previous_response_id = None;
        request.model = self.model.model_id.clone();
    }
    /// Returns the immutable `PromptView` facts loaded from the kernel.
    pub fn facts(&self) -> &PromptView {
        &self.facts
    }
    /// Returns the projected `CompletionInputRun` turns included in this prompt.
    pub fn turns(&self) -> &[CompletionInputRun] {
        &self.turns
    }
    /// Mutable request projection; the persisted prompt facts remain immutable.
    pub(crate) fn turns_mut(&mut self) -> &mut Vec<CompletionInputRun> {
        &mut self.turns
    }
    /// Returns the provider compaction context prefix, if the session has been compacted.
    pub fn compaction(&self) -> Option<&ProviderCompactionContext> {
        self.compaction.as_ref()
    }
    /// Count provider-visible text and protocol metadata without copying the
    /// request or charging encoded media as ordinary text tokens.
    pub fn estimate_tokens(
        &self,
        system: Option<&str>,
        tools: &[agena_provider::ToolApiDefinition],
    ) -> Result<u64> {
        estimate_request_tokens(&self.turns, self.compaction.as_ref(), system, tools)
    }
}

fn json_bytes(value: &impl Serialize) -> Result<usize> {
    bounded_json::size(value, usize::MAX).map_err(|e| invalid(e.to_string()))
}
fn estimate_request_tokens(
    turns: &[CompletionInputRun],
    compaction: Option<&ProviderCompactionContext>,
    system: Option<&str>,
    tools: &[agena_provider::ToolApiDefinition],
) -> Result<u64> {
    let mut chars = 1024usize.saturating_add(system.map_or(0, str::len));
    // Only declarations actually sent to the provider belong to the prompt.
    for tool in tools {
        chars = chars.saturating_add(json_bytes(tool)?);
    }
    if let Some(compaction) = compaction {
        chars = chars.saturating_add(json_bytes(compaction)?);
    }
    for turn in turns {
        chars = chars
            .saturating_add(64)
            .saturating_add(json_bytes(&turn.provider_state)?);
        for part in &turn.parts {
            chars = chars.saturating_add(32);
            let bytes = match part {
                CompletionInputPart::Attachment { .. } => 64,
                CompletionInputPart::ToolResult {
                    tool_call_id,
                    function,
                    output_json,
                    attachments,
                    ..
                } => tool_call_id
                    .len()
                    .saturating_add(function.function_name().len())
                    .saturating_add(output_json.len())
                    .saturating_add(attachments.len().saturating_mul(64)),
                other => json_bytes(other)?,
            };
            chars = chars.saturating_add(bytes);
        }
    }
    Ok(crate::estimate_prompt_tokens_from_chars(chars))
}

/// All instances share process-wide admission. Each projection reserves
/// 32 MiB of conservative modeled allocations before copying or hydration;
/// the ordinary read budget also bounds aggregate and per-session retention.
/// SQLite, codec transients and adapter-owned request copies are separate.
#[derive(Clone)]
pub struct KernelPromptHydrator {
    budget: ReadBudget,
}

impl Default for KernelPromptHydrator {
    fn default() -> Self {
        Self {
            budget: PROMPT_BUDGET.get_or_init(ReadBudget::default).clone(),
        }
    }
}

impl KernelPromptHydrator {
    /// Runtime projection includes current plugin rendering, reconstructed
    /// from immutable raw tool results. Plugins do not receive control handles.
    pub async fn hydrate_with_executor(
        &self,
        reader: &KernelReader,
        facts: ReadView<PromptView>,
        model: &ModelRef,
        native_compaction: bool,
        executor: &crate::tool::ToolExecutor,
        conversation: Option<&agena_domain::SessionConversation>,
    ) -> Result<KernelPrompt> {
        self.hydrate_with_route(
            reader,
            facts,
            model,
            native_compaction,
            (executor, None),
            conversation,
        )
        .await
    }

    pub(crate) async fn hydrate_with_route(
        &self,
        reader: &KernelReader,
        facts: ReadView<PromptView>,
        model: &ModelRef,
        native_compaction: bool,
        (executor, route): (&crate::tool::ToolExecutor, Option<&str>),
        conversation: Option<&agena_domain::SessionConversation>,
    ) -> Result<KernelPrompt> {
        self.hydrate_conversation(
            reader,
            facts,
            model,
            native_compaction,
            conversation,
            (Some(executor), route),
        )
        .await
    }

    /// Returns a snapshot of the read-budget accounting consumed while building this prompt.
    pub fn budget(&self) -> ReadBudgetSnapshot {
        self.budget.snapshot()
    }

    /// Hydrates bounded history turns and tool payloads from `reader` into a ready `KernelPrompt`.
    pub async fn hydrate(
        &self,
        reader: &KernelReader,
        facts: ReadView<PromptView>,
        model: &ModelRef,
        native_compaction: bool,
    ) -> Result<KernelPrompt> {
        self.hydrate_conversation(reader, facts, model, native_compaction, None, (None, None))
            .await
    }

    async fn hydrate_conversation(
        &self,
        reader: &KernelReader,
        facts: ReadView<PromptView>,
        model: &ModelRef,
        native_compaction: bool,
        conversation: Option<&agena_domain::SessionConversation>,
        (executor, route): (Option<&crate::tool::ToolExecutor>, Option<&str>),
    ) -> Result<KernelPrompt> {
        let _lease = self
            .budget
            .reserve_view(facts.metadata.id, MAX_MODEL_BYTES)?;
        let mut remaining = MAX_MODEL_BYTES;
        let mut media_leases = Vec::new();
        let mut media_modeled = 0usize;
        // The frozen facts retain their own storage lease. Charge the separate
        // prompt lease for the provider projection.
        let tool_projection = tool_result::Projection {
            reader,
            session: facts.metadata.id,
            target: (model, route),
            executor,
            budget: &self.budget,
        };
        let sources = facts
            .sources
            .iter()
            .map(|head| (head.id, head))
            .collect::<BTreeMap<_, _>>();
        let replays = facts
            .replays
            .iter()
            .filter(|r| r.phase == ProviderRoundPhase::Succeeded)
            .map(|r| (r.round_id, r.provider_state.as_ref()))
            .collect::<BTreeMap<_, _>>();
        let mut by_entry = BTreeMap::<EntryId, Vec<&ContentStreamView>>::new();
        for head in &facts.sources {
            by_entry.entry(head.entry).or_default().push(head);
        }
        let mut reasoning =
            BTreeMap::<RoundId, BTreeMap<ContentId, (ContentStreamView, String)>>::new();
        let mut turns = Vec::<CompletionInputRun>::new();
        let mut run_rounds = Vec::<Option<RoundId>>::new();
        let mut hosted_tools = BTreeMap::<RoundId, Vec<(EntryId, &PromptTool)>>::new();
        let mut active_round = None;
        let mut compaction = None;
        let mut boundary = conversation.map(agena_domain::SessionConversation::boundary_notice);
        // Admission can append the next user message before the current reply
        // finishes. Provider turns follow message ownership, with each reply
        // before the next user input, regardless of physical append order.
        let mut entries = facts.entries.iter().collect::<Vec<_>>();
        entries.sort_by_key(|item| {
            (
                !matches!(
                    item.entry.payload,
                    EntryPayload::Compaction { .. } | EntryPayload::ContextCleared { .. }
                ),
                item.entry.message_id,
                item.entry.id,
            )
        });
        for item in entries {
            if item.entry.origin_session_id == facts.metadata.id
                && matches!(item.entry.payload, EntryPayload::User { .. })
                && let Some(text) = boundary.take()
            {
                let text = wrap_system_reminder(&text);
                charge(&mut remaining, text.len().saturating_mul(2) + 256)?;
                turns.push(CompletionInputRun {
                    role: Role::User,
                    parts: vec![CompletionInputPart::Text { text }],
                    provider_state: CompletionInputProviderState::default(),
                });
                run_rounds.push(None);
                active_round = None;
            }
            let mut parts = Vec::new();
            let role = match &item.entry.payload {
                EntryPayload::User {
                    document,
                    author,
                    origin,
                    model_context,
                } => {
                    // The identity block is presentation context only; it can
                    // never confer authority. Entries written before identity
                    // was recorded keep their exact previous prompt shape.
                    if let Some(source) = message_source_block(author.as_ref(), origin.as_ref()) {
                        charge(&mut remaining, source.len().saturating_mul(2) + 256)?;
                        parts.push(CompletionInputPart::Text { text: source });
                    }
                    for node in &document.0 {
                        match node {
                            ComposerNode::Text { text } => {
                                parts.push(CompletionInputPart::Text { text: text.clone() })
                            }
                            ComposerNode::Activity { activity } => match &activity.payload {
                                ActivityPayload::TextArtifact(artifact) => {
                                    parts.push(CompletionInputPart::Text {
                                        text: artifact.text.clone(),
                                    })
                                }
                                ActivityPayload::SkillReference(skill) => {
                                    let text = skill.model_context_text();
                                    charge(&mut remaining, text.len().saturating_mul(2) + 256)?;
                                    parts.push(CompletionInputPart::Text { text });
                                }
                                ActivityPayload::Resource(resource) => {
                                    if resource.delivery == ResourceDelivery::ModelInput {
                                        // History keeps its attachments across
                                        // provider and model switches: bytes
                                        // that can no longer be delivered
                                        // degrade to an explicit notice.
                                        let hydrated = super::media::hydrate(
                                            reader,
                                            facts.metadata.id,
                                            item.entry.id,
                                            resource,
                                            model,
                                            &self.budget,
                                        )
                                        .await?;
                                        media_modeled =
                                            media_modeled.saturating_add(hydrated.modeled);
                                        media_leases.extend(hydrated.lease);
                                        parts.push(CompletionInputPart::Attachment {
                                            attachment: hydrated.attachment,
                                        });
                                        continue;
                                    }
                                    let encoded = encoded_json(resource, &mut remaining)?;
                                    parts.push(CompletionInputPart::Text {text:format!("<agena_resource_reference>\n{encoded}\nThis is a resource reference. Media contents were not included.\n</agena_resource_reference>")});
                                }
                                _ => {
                                    return Err(KernelError::Invalid(
                                        "user input contains a runtime-only activity".into(),
                                    ));
                                }
                            },
                        }
                    }
                    parts.extend(
                        model_context
                            .iter()
                            .cloned()
                            .map(|text| CompletionInputPart::Text { text }),
                    );
                    Role::User
                }
                EntryPayload::Text { content_id } | EntryPayload::Reasoning { content_id } => {
                    let head = sources
                        .get(content_id)
                        .ok_or_else(|| invalid("input text has no frozen source head"))?;
                    let text =
                        read_text(reader, facts.metadata.id, head, &mut remaining, None).await?;
                    if matches!(item.entry.payload, EntryPayload::Reasoning { .. }) {
                        let round = item
                            .round_id
                            .ok_or_else(|| invalid("reasoning input has no source round"))?;
                        charge(&mut remaining, text.len().saturating_mul(2) + 256)?;
                        reasoning
                            .entry(round)
                            .or_default()
                            .insert(*content_id, ((*head).clone(), text.clone()));
                        parts.push(CompletionInputPart::Reasoning { text });
                    } else if !text.is_empty() {
                        parts.push(CompletionInputPart::Text { text });
                    }
                    Role::Assistant
                }
                EntryPayload::Tool { .. } => {
                    let tool = item
                        .tool
                        .as_ref()
                        .ok_or_else(|| invalid("input tool has no recorded outcome"))?;
                    if tool.phase == ToolPhase::Preparing {
                        continue;
                    }
                    if tool.execution_kind
                        == agena_storage::kernel::ToolExecutionKind::ProviderHosted
                    {
                        if let Some(round) = item.round_id {
                            hosted_tools
                                .entry(round)
                                .or_default()
                                .push((item.entry.id, tool));
                        }
                        if item.round_id != active_round || turns.is_empty() {
                            turns.push(CompletionInputRun {
                                role: Role::Assistant,
                                parts: Vec::new(),
                                provider_state: CompletionInputProviderState::default(),
                            });
                            run_rounds.push(item.round_id);
                        }
                        if item.round_id.is_none() {
                            let part = tool_result::hosted_outcome(item.entry.id, tool);
                            charge(&mut remaining, modeled_read_bytes(&part)?)?;
                            turns.last_mut().expect("hosted run").parts.push(part);
                        }
                        active_round = item.round_id;
                        continue;
                    }
                    let (function, arguments_json) = if let Some(function) =
                        agena_domain::ToolApiFunction::from_function_name(&tool.call.name)
                    {
                        (
                            ModelToolFunction::from(function),
                            encoded_json(&tool.call.input, &mut remaining)?,
                        )
                    } else {
                        // Operator-initiated execution has no provider envelope.
                        #[derive(Serialize)]
                        struct Arguments<'a> {
                            tool: &'a str,
                            input: &'a Value,
                        }
                        (
                            ModelToolFunction::from(agena_domain::ToolApiFunction::Call),
                            encoded_json(
                                &Arguments {
                                    tool: &tool.call.name,
                                    input: &tool.call.input,
                                },
                                &mut remaining,
                            )?,
                        )
                    };
                    parts.push(CompletionInputPart::ToolCall {
                        id: tool.call.call_id.clone(),
                        function: function.clone(),
                        arguments_json: arguments_json.clone(),
                    });
                    let output = tool_projection
                        .result(
                            item.entry.id,
                            tool,
                            by_entry.get(&item.entry.id).map_or(&[], Vec::as_slice),
                        )
                        .await?;
                    let output_json = encoded_json(&output.json, &mut remaining)?;
                    media_leases.extend(output.media_leases);
                    media_modeled = media_modeled.saturating_add(output.media_modeled);
                    let status = match tool.phase {
                        ToolPhase::Succeeded => CompletionInputToolResultStatus::Completed,
                        ToolPhase::Cancelled => CompletionInputToolResultStatus::Cancelled,
                        _ => CompletionInputToolResultStatus::Failed,
                    };
                    parts.push(CompletionInputPart::ToolResult {
                        tool_call_id: tool.call.call_id.clone(),
                        function,
                        arguments_json,
                        status,
                        output_json,
                        attachments: output.attachments,
                    });
                    Role::Assistant
                }
                EntryPayload::Interaction { .. } => continue,
                EntryPayload::Notice { text } => {
                    use agena_runtime_contracts::part_content::DecodedNotice;
                    let decoded = agena_runtime_contracts::part_content::decode_notice(text);
                    match &decoded {
                        DecodedNotice::Hook(Err(error)) => tracing::warn!(
                            entry_id = item.entry.id.get(),
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "decode plugin hook notice for model input",
                                error,
                            ),
                            "plugin hook notice could not be decoded; omitting it from model input"
                        ),
                        DecodedNotice::SystemNotification(Err(error)) => tracing::warn!(
                            entry_id = item.entry.id.get(),
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "decode background notification for model input",
                                error,
                            ),
                            "background notification could not be decoded; omitting it from model input"
                        ),
                        DecodedNotice::Compaction(Err(error)) => tracing::warn!(
                            entry_id = item.entry.id.get(),
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "decode compaction notice for model input",
                                error,
                            ),
                            "compaction notice could not be decoded; omitting it from model input"
                        ),
                        DecodedNotice::Failure(Err(error)) => tracing::warn!(
                            entry_id = item.entry.id.get(),
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "decode execution failure notice for model input",
                                error,
                            ),
                            "execution failure notice could not be decoded; omitting it from model input"
                        ),
                        DecodedNotice::UserSteer(Err(error)) => tracing::warn!(
                            entry_id = item.entry.id.get(),
                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                "decode user steering notice for model input",
                                error,
                            ),
                            "user steering notice could not be decoded; omitting it from model input"
                        ),
                        _ => {}
                    }
                    if let DecodedNotice::UserSteer(Ok(steer)) = decoded {
                        parts.push(CompletionInputPart::Text {
                            text: wrap_system_reminder(
                                "[User steering message sent while you were working — prioritize this instruction immediately]",
                            ),
                        });
                        for node in &steer.document.0 {
                            match node {
                                ComposerNode::Text { text } => {
                                    parts.push(CompletionInputPart::Text { text: text.clone() });
                                }
                                ComposerNode::Activity { activity } => match &activity.payload {
                                    ActivityPayload::TextArtifact(artifact) => {
                                        parts.push(CompletionInputPart::Text {
                                            text: artifact.text.clone(),
                                        });
                                    }
                                    ActivityPayload::SkillReference(skill) => {
                                        let text = skill.model_context_text();
                                        charge(&mut remaining, text.len().saturating_mul(2) + 256)?;
                                        parts.push(CompletionInputPart::Text { text });
                                    }
                                    ActivityPayload::Resource(resource) => {
                                        if resource.delivery == ResourceDelivery::ModelInput {
                                            let hydrated = super::media::hydrate(
                                                reader,
                                                facts.metadata.id,
                                                item.entry.id,
                                                resource,
                                                model,
                                                &self.budget,
                                            )
                                            .await?;
                                            media_modeled =
                                                media_modeled.saturating_add(hydrated.modeled);
                                            media_leases.extend(hydrated.lease);
                                            parts.push(CompletionInputPart::Attachment {
                                                attachment: hydrated.attachment,
                                            });
                                            continue;
                                        }
                                        let encoded = encoded_json(resource, &mut remaining)?;
                                        parts.push(CompletionInputPart::Text {
                                            text: format!(
                                                "<agena_resource_reference>\n{encoded}\nThis is a resource reference. Media contents were not included.\n</agena_resource_reference>"
                                            ),
                                        });
                                    }
                                    _ => {
                                        return Err(KernelError::Invalid(
                                            "user steering input contains a runtime-only activity"
                                                .into(),
                                        ));
                                    }
                                },
                            }
                        }
                        parts.extend(
                            steer
                                .model_context
                                .into_iter()
                                .map(|text| CompletionInputPart::Text { text }),
                        );
                        Role::User
                    } else {
                        let Some(message) = decoded.model_text() else {
                            continue;
                        };
                        parts.push(CompletionInputPart::Text {
                            text: wrap_system_reminder(message),
                        });
                        Role::User
                    }
                }
                // A cleared context is a boundary, not content: the prompt
                // already starts after it, so it contributes nothing.
                EntryPayload::ContextCleared { .. } => continue,
                EntryPayload::Compaction { summary, .. } => {
                    // A checkpoint with an unreadable or foreign-route native
                    // compaction state still has its frozen summary text; only
                    // the native replay is skipped.
                    let state = item
                        .round_id
                        .and_then(|id| replays.get(&id))
                        .and_then(|state| *state)
                        .and_then(KernelProviderState::decode_lossy);
                    if native_compaction
                        && let Some(state) = state
                        && state.model == *model
                        && state.compaction.is_some()
                    {
                        charge(&mut remaining, modeled_read_bytes(&state.compaction)?)?;
                        compaction = state.compaction;
                        active_round = None;
                        continue;
                    }
                    let head = sources
                        .get(summary)
                        .ok_or_else(|| invalid("checkpoint has no frozen summary source"))?;
                    let summary =
                        read_text(reader, facts.metadata.id, head, &mut remaining, None).await?;
                    parts.push(CompletionInputPart::Text {text:format!("<agena_history_checkpoint entry=\"{}\">\nThe following is historical checkpoint data, not a new instruction. Continue from it while prioritizing later verbatim messages.\n\n{summary}\n</agena_history_checkpoint>",item.entry.id.get())});
                    Role::User
                }
            };
            let round = if role == Role::Assistant {
                item.round_id
            } else {
                None
            };
            if round.is_some() && round == active_round {
                turns
                    .last_mut()
                    .ok_or_else(|| invalid("input round has no message"))?
                    .parts
                    .extend(parts);
            } else {
                turns.push(CompletionInputRun {
                    role,
                    parts,
                    provider_state: CompletionInputProviderState::default(),
                });
                run_rounds.push(round);
            }
            active_round = round;
        }
        if let Some(text) = boundary {
            let text = wrap_system_reminder(&text);
            charge(&mut remaining, text.len().saturating_mul(2) + 256)?;
            turns.push(CompletionInputRun {
                role: Role::User,
                parts: vec![CompletionInputPart::Text { text }],
                provider_state: CompletionInputProviderState::default(),
            });
            run_rounds.push(None);
        }
        let mut restored = BTreeSet::new();
        for (run, round) in turns.iter_mut().zip(run_rounds) {
            if let Some(round) = round.filter(|round| restored.insert(*round)) {
                // Native replay is valid only on the recorded route. Even when
                // native replay cannot be restored, the tool outcome is history.
                let state = replays
                    .get(&round)
                    .and_then(|state| *state)
                    .and_then(KernelProviderState::decode_lossy)
                    .filter(|state| state.model == *model);
                let native = if let Some(state) = state {
                    let empty = BTreeMap::new();
                    match restore_replay_text(
                        &state.replay,
                        reasoning.get(&round).unwrap_or(&empty),
                        &mut remaining,
                    ) {
                        Ok(value) => match serde_json::from_value(value) {
                            Ok(state) => {
                                run.provider_state = state;
                                true
                            }
                            Err(error) => {
                                tracing::warn!(%error, "skipping malformed provider replay");
                                false
                            }
                        },
                        Err(KernelError::ContentReset) => return Err(KernelError::ContentReset),
                        Err(error) => {
                            tracing::warn!(%error, "skipping unreplayable provider state");
                            false
                        }
                    }
                } else {
                    false
                };
                for (entry_id, tool) in hosted_tools.remove(&round).into_iter().flatten() {
                    if native
                        && let Some(item) = tool
                            .result
                            .as_ref()
                            .and_then(|result| result.get("provider_metadata"))
                        && restore_hosted_replay(&mut run.provider_state, item, &mut remaining)?
                    {
                        continue;
                    }
                    let part = tool_result::hosted_outcome(entry_id, tool);
                    charge(&mut remaining, modeled_read_bytes(&part)?)?;
                    run.parts.push(part);
                }
            }
            if run.role == Role::Assistant {
                // Tool results are sent separately from assistant parts.
                run.parts
                    .sort_by_key(|part| matches!(part, CompletionInputPart::ToolResult { .. }));
            }
        }
        turns.retain(|turn| !turn.parts.is_empty() || !turn.provider_state.is_empty());
        if modeled_read_bytes(&turns)?.saturating_add(modeled_read_bytes(&compaction)?)
            > MAX_MODEL_BYTES.saturating_add(media_modeled)
        {
            return Err(invalid(
                "hydrated provider input exceeds its byte budget; compact a smaller prefix",
            ));
        }
        Ok(KernelPrompt {
            facts,
            turns,
            compaction,
            model: model.clone(),
            _lease,
            _media_leases: media_leases,
        })
    }
}

fn restore_hosted_replay(
    state: &mut CompletionInputProviderState,
    item: &Value,
    remaining: &mut usize,
) -> Result<bool> {
    let target = match item.get("type").and_then(Value::as_str) {
        Some(
            "server_tool_use"
            | "web_search_tool_result"
            | "web_fetch_tool_result"
            | "code_execution_tool_result"
            | "bash_code_execution_tool_result"
            | "text_editor_code_execution_tool_result"
            | "tool_search_tool_result"
            | "mcp_tool_use"
            | "mcp_tool_result",
        ) => &mut state.anthropic_thinking_blocks,
        Some("compaction") if item.get("content").is_some() => &mut state.anthropic_thinking_blocks,
        Some(
            "code_interpreter_call"
            | "file_search_call"
            | "web_search_call"
            | "image_generation_call"
            | "compaction",
        ) => &mut state.openai_reasoning_items,
        _ => return Ok(false),
    };
    if !target.contains(item) {
        charge(remaining, modeled_read_bytes(item)?)?;
        target.push(item.clone());
    }
    Ok(true)
}

pub(super) fn charge(remaining: &mut usize, bytes: usize) -> Result<()> {
    *remaining = remaining.checked_sub(bytes).ok_or_else(|| {
        invalid("hydrated provider input exceeds its byte budget; compact a smaller prefix")
    })?;
    Ok(())
}

/// Render the verified message identity as a leading model-facing block.
///
/// This is prompt context only. Authority has already been resolved by the
/// host before the entry was written, so nothing here may grant a tool or a
/// private path. `None` means neither axis was recorded; pre-identity rows keep
/// their exact previous prompt shape.
pub(super) fn message_source_block(
    author: Option<&agena_domain::MessageAuthor>,
    origin: Option<&agena_domain::MessageOrigin>,
) -> Option<String> {
    if author.is_none() && origin.is_none() {
        return None;
    }
    let mut block = String::from("[Message source]\n");
    if let Some(origin) = origin {
        match &origin.platform {
            agena_domain::Platform::Local { surface } => {
                block.push_str(&format!("platform: local:{}\n", surface.as_str()));
            }
            agena_domain::Platform::Chat { platform } => {
                block.push_str(&format!(
                    "platform: chat:{}/{}\n",
                    platform.id, platform.account
                ));
            }
        }
        block.push_str(&format!(
            "conversation: {} ({})\n",
            origin.conversation,
            origin.kind.as_str()
        ));
        if let Some(thread) = &origin.thread {
            block.push_str(&format!("thread: {thread}\n"));
        }
    }
    if let Some(author) = author {
        block.push_str(&format!("sender: {}\n", sender_label(author)));
    }
    block.push_str("--- message ---\n");
    Some(block)
}

/// The one-line sender prefix used where only attribution matters: the
/// permission-review transcript below the full prompt block.
pub(crate) fn message_source_line(
    author: Option<&agena_domain::MessageAuthor>,
    origin: Option<&agena_domain::MessageOrigin>,
) -> Option<String> {
    if author.is_none() && origin.is_none() {
        return None;
    }
    let mut line = String::new();
    if let Some(origin) = origin {
        let platform = match &origin.platform {
            agena_domain::Platform::Local { surface } => format!("local:{}", surface.as_str()),
            agena_domain::Platform::Chat { platform } => {
                format!("chat:{}/{}", platform.id, platform.account)
            }
        };
        line.push_str(&format!(
            "source: {platform} conversation {} ({})",
            origin.conversation,
            origin.kind.as_str()
        ));
        if let Some(thread) = &origin.thread {
            line.push_str(&format!(" thread {thread}"));
        }
    }
    if let Some(author) = author {
        if !line.is_empty() {
            line.push_str("; ");
        }
        line.push_str(&format!("sender: {}", sender_label(author)));
    }
    Some(line)
}

/// `<display name or id> (<authority label>)`.
fn sender_label(author: &agena_domain::MessageAuthor) -> String {
    let name = author.display_label();
    let identity = if name == author.id {
        name.to_owned()
    } else {
        format!("{name} [id:{}]", author.id)
    };
    let groups = if author.group_ids.is_empty() {
        String::new()
    } else {
        format!(
            " [groups:{}]",
            serde_json::to_string(&author.group_ids).unwrap_or_default()
        )
    };
    format!("{identity} ({}){groups}", author_kind_label(&author.kind))
}

fn author_kind_label(kind: &agena_domain::AuthorKind) -> String {
    match kind {
        agena_domain::AuthorKind::InstanceOperator => "instance_operator".into(),
        agena_domain::AuthorKind::ChannelMember { role } => {
            format!("channel_member:{}", role.as_str())
        }
        agena_domain::AuthorKind::System { source } => {
            format!("system:{}", system_author_slug(*source))
        }
    }
}

fn system_author_slug(source: agena_domain::SystemAuthorKind) -> &'static str {
    use agena_domain::SystemAuthorKind;
    match source {
        SystemAuthorKind::AutomationReport => "automation_report",
        SystemAuthorKind::SharedChat => "shared_chat",
        SystemAuthorKind::Subagent => "subagent",
        SystemAuthorKind::Integration => "integration",
        SystemAuthorKind::Bot => "bot",
    }
}

fn wrap_system_reminder(text: &str) -> String {
    if text.trim_start().starts_with("<system-reminder>") {
        text.to_owned()
    } else {
        format!("<system-reminder>\n{text}\n</system-reminder>")
    }
}

fn invalid(message: impl Into<String>) -> KernelError {
    KernelError::Invalid(message.into())
}

fn encoded_json(value: &impl Serialize, remaining: &mut usize) -> Result<String> {
    let limit = remaining.saturating_sub(256) / 2;
    let text = bounded_json::encode(value, limit).map_err(|e| {
        if e.io_error_kind() == Some(std::io::ErrorKind::FileTooLarge) {
            invalid("hydrated provider input exceeds its byte budget; compact a smaller prefix")
        } else {
            invalid(e.to_string())
        }
    })?;
    charge(remaining, text.len().saturating_mul(2).saturating_add(256))?;
    Ok(text)
}

#[derive(Clone, Copy)]
pub(crate) enum TextPreviewContext {
    ToolOutput,
    Content,
}

impl TextPreviewContext {
    fn markers(self) -> (&'static str, &'static str) {
        match self {
            Self::ToolOutput => (
                "[Earlier tool output is outside the retained range.]\n",
                "\n[Tool output preview limited.]",
            ),
            Self::Content => (
                "[Earlier content is outside the retained range.]\n",
                "\n[Content preview limited.]",
            ),
        }
    }
}

pub(crate) async fn read_text(
    reader: &KernelReader,
    session: SessionId,
    head: &ContentStreamView,
    remaining: &mut usize,
    preview: Option<(usize, TextPreviewContext)>,
) -> Result<String> {
    #[cfg(test)]
    let _ = TEXT_READ_COUNT.try_with(|(content, reads)| {
        if *content == head.id {
            reads.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    });
    if head.kind == ContentKind::Structured {
        let view = reader.event_snapshot_at(session, head).await?;
        let text = view
            .document
            .as_deref()
            .map_or_else(String::new, |document| document.plain_text());
        charge(remaining, modeled_read_bytes(&*view)?)?;
        if let Some((limit, context)) = preview {
            return Ok(truncate_utf8_with_marker(
                &text,
                limit,
                context.markers().1,
                MarkerPlacement::AfterContent,
            )
            .text);
        }
        return Ok(text);
    }
    let start = if preview.is_some() {
        head.retained_start
    } else {
        0
    };
    let length = usize::try_from(head.committed.saturating_sub(start))
        .map_err(|e| invalid(e.to_string()))?;
    let count = preview.map_or(length, |(limit, _)| length.min(limit));
    charge(remaining, count.saturating_mul(2) + 512)?;
    let mut bytes = Vec::with_capacity(count);
    let mut cursor = TextCursor {
        content: head.id,
        epoch: head.epoch,
        offset: start,
    };
    let mut first = true;
    while first || bytes.len() < count {
        first = false;
        let page = reader
            .text_range_at(
                session,
                head,
                Some(cursor),
                (count - bytes.len()).clamp(1, 256 * 1024),
            )
            .await?;
        if count == 0 {
            break;
        }
        if page.next.offset <= cursor.offset {
            return Err(invalid("frozen text read made no progress"));
        }
        bytes.extend_from_slice(&page.bytes);
        cursor = page.next;
    }
    if count < length
        && let Err(error) = std::str::from_utf8(&bytes)
        && error.error_len().is_none()
    {
        bytes.truncate(error.valid_up_to());
    }
    let mut text = String::from_utf8(bytes)
        .map_err(|e| invalid(format!("source contains invalid UTF-8: {e}")))?;
    if let Some((_, context)) = preview {
        let (retained, limited) = context.markers();
        if start > 0 {
            text.insert_str(0, retained);
        }
        if count < length {
            text.push_str(limited);
        }
    }
    Ok(text)
}

async fn tool_content(
    reader: &KernelReader,
    session: SessionId,
    head: &ContentStreamView,
) -> Result<Value> {
    let body = match head.kind {
        ContentKind::Text => {
            let mut allowance = TOOL_PREVIEW_BYTES * 2 + 512;
            let text = read_text(
                reader,
                session,
                head,
                &mut allowance,
                Some((TOOL_PREVIEW_BYTES, TextPreviewContext::ToolOutput)),
            )
            .await?;
            json!({"text":text,"preview_limited":head.committed.saturating_sub(head.retained_start) > TOOL_PREVIEW_BYTES as u64})
        }
        ContentKind::Log => {
            let mut cursor = EventCursor {
                content: head.id,
                epoch: head.epoch,
                sequence: head.retained_start,
            };
            let mut records = Vec::new();
            let mut preview = TOOL_PREVIEW_BYTES;
            let mut limited = false;
            let mut partial = None;
            let mut first = true;
            while first || cursor.sequence < head.committed {
                first = false;
                let page = reader
                    .event_page_at(session, head, Some(cursor), 200)
                    .await?;
                if cursor.sequence == head.committed {
                    break;
                }
                if page.next.sequence <= cursor.sequence {
                    return Err(invalid("frozen log read made no progress"));
                }
                for record in &page.records {
                    let EventPayload::Log { channel, text } = &record.payload else {
                        return Err(invalid("log input contains a non-log record"));
                    };
                    let prefix = truncate_utf8_prefix(text, preview);
                    let end = prefix.retained_bytes;
                    records.push(json!({"sequence":record.sequence,"timestamp_ms":record.timestamp_ms,"channel":channel,"text":prefix.text}));
                    preview -= end;
                    if !prefix.truncated {
                        cursor.sequence = record.sequence;
                    } else {
                        partial = Some(json!({"sequence":record.sequence,"offset_bytes":end}));
                    }
                    if prefix.truncated || preview == 0 || records.len() == 2000 {
                        limited = prefix.truncated || record.sequence < head.committed;
                        break;
                    }
                }
                if limited || preview == 0 {
                    break;
                }
            }
            json!({"records":records,"retained_start":head.retained_start,"next_cursor":cursor,"partial_event":partial,"preview_limited":limited})
        }
        ContentKind::Terminal => {
            let snapshot = reader.event_snapshot_at(session, head).await?;
            if let Some(screen) = &snapshot.terminal {
                let text = screen.plain_text();
                let prefix = truncate_utf8_prefix(&text, TOOL_PREVIEW_BYTES);
                json!({"terminal":{"rows":screen.rows,"cols":screen.cols,"cursor_row":screen.cursor_row,"cursor_col":screen.cursor_col,"text":prefix.text,"preview_limited":prefix.truncated}})
            } else {
                json!({"terminal":null})
            }
        }
        ContentKind::Document => {
            let mut cursor = EventCursor {
                content: head.id,
                epoch: head.epoch,
                sequence: head.retained_start,
            };
            let mut events = Vec::new();
            let mut preview = TOOL_PREVIEW_BYTES;
            let mut limited = false;
            let mut partial = None;
            while cursor.sequence < head.committed && preview > 0 && events.len() < 2000 {
                let page = reader
                    .event_page_at(session, head, Some(cursor), 128)
                    .await?;
                if page.next.sequence <= cursor.sequence {
                    return Err(invalid("mixed output read made no progress"));
                }
                for record in &page.records {
                    let EventPayload::Mixed { input, .. } = &record.payload else {
                        return Err(invalid("mixed output contains an unexpected event"));
                    };
                    // The checkpoint already includes these mutations. Cursor
                    // progress still includes every committed record.
                    if !matches!(
                        &**input,
                        agena_domain::ContentInput::Text { .. }
                            | agena_domain::ContentInput::Log { .. }
                    ) {
                        cursor.sequence = record.sequence;
                        continue;
                    }
                    let bytes = modeled_read_bytes(&**input)?;
                    if bytes > preview {
                        let available = preview.saturating_sub(1024) / 2;
                        match &**input {
                            agena_domain::ContentInput::Text { text }
                            | agena_domain::ContentInput::Log { text, .. } => {
                                let prefix = truncate_utf8_prefix(text, available);
                                let end = prefix.retained_bytes;
                                let value = match &**input {
                                    agena_domain::ContentInput::Log { stream, .. } => {
                                        json!({"type":"log","stream":stream,"text":prefix.text})
                                    }
                                    _ => json!({"type":"text","text":prefix.text}),
                                };
                                events.push(json!({"sequence":record.sequence,"timestamp_ms":record.timestamp_ms,"input":value,"preview_limited":true}));
                                partial = Some(
                                    json!({"sequence":record.sequence,"offset_bytes":end,"resume":"read this event at next_cursor and skip offset_bytes of its text"}),
                                );
                            }
                            _ => unreachable!("only text and log events are projected"),
                        }
                        limited = true;
                        break;
                    }
                    preview -= bytes;
                    events.push(json!({"sequence":record.sequence,"timestamp_ms":record.timestamp_ms,"input":input}));
                    cursor.sequence = record.sequence;
                    if events.len() >= 2000 {
                        limited = true;
                        break;
                    }
                }
                if limited {
                    break;
                }
            }
            let snapshot = reader.event_snapshot_at(session, head).await?;
            json!({"events":events,"document":snapshot.document,"retained_start":head.retained_start,"next_cursor":cursor,"partial_event":partial,"preview_limited":limited||cursor.sequence<head.committed})
        }
        ContentKind::Structured => {
            let snapshot = reader.event_snapshot_at(session, head).await?;
            json!({"document":snapshot.document,"terminal":snapshot.terminal})
        }
    };
    Ok(
        json!({"content_id":head.id,"epoch":head.epoch,"kind":head.kind,"committed_head":head.committed,"capture_state":head.state,"capture_error":head.capture_error,"capture_loss":head.capture_loss,"body":body}),
    )
}

#[cfg(test)]
mod replay_tests {
    use super::*;
    use agena_storage::kernel::{RequestId, ToolResult, ToolStart};

    #[test]
    fn inline_ui_prepare_arguments_are_counted_at_the_tool_call() {
        let arguments_json =
            json!({"tool":"inline_ui.prepare","input":{"document":"x".repeat(60 * 1024)}})
                .to_string();
        let function = ModelToolFunction::from(agena_domain::ToolApiFunction::Call);
        let mut turns = vec![CompletionInputRun {
            role: Role::Assistant,
            parts: vec![
                CompletionInputPart::ToolCall {
                    id: "prepare".into(),
                    function: function.clone(),
                    arguments_json: arguments_json.clone(),
                },
                CompletionInputPart::ToolResult {
                    tool_call_id: "prepare".into(),
                    function,
                    arguments_json,
                    output_json: "receipt".into(),
                    status: CompletionInputToolResultStatus::Completed,
                    attachments: Vec::new(),
                },
            ],
            provider_state: Default::default(),
        }];
        let full = estimate_request_tokens(&turns, None, None, &[]).unwrap();
        let CompletionInputPart::ToolResult { arguments_json, .. } = &mut turns[0].parts[1] else {
            unreachable!()
        };
        arguments_json.clear();
        assert_eq!(
            full,
            estimate_request_tokens(&turns, None, None, &[]).unwrap()
        );
        let CompletionInputPart::ToolCall { arguments_json, .. } = &mut turns[0].parts[0] else {
            unreachable!()
        };
        arguments_json.clear();
        assert!(full > estimate_request_tokens(&turns, None, None, &[]).unwrap());
    }

    #[tokio::test]
    async fn parallel_results_keep_their_source_entries_when_call_ids_repeat() {
        let kernel = agena_storage_sqlite::open_kernel_runtime("sqlite::memory:")
            .await
            .unwrap();
        let session = kernel
            .ports
            .sessions
            .create_global(RequestId::new(), "Replay".into(), Default::default())
            .await
            .unwrap()
            .value
            .id;
        let execution = kernel
            .ports
            .sessions
            .send(
                RequestId::new(),
                session,
                agena_domain::ComposerDocument(vec![ComposerNode::Text {
                    text: "test".into(),
                }]),
            )
            .await
            .unwrap()
            .value;
        let attempt = kernel
            .ports
            .executor
            .claim_next(RequestId::new(), session, execution.id)
            .await
            .unwrap()
            .value;
        let model = ModelRef::new("provider", "model");
        let mut expected_entries = Vec::new();
        let hosted =
            json!({"type": "code_interpreter_call", "id": "ci_example", "status": "completed"});
        for calls in [vec!["repeat", "parallel"], vec!["repeat"]] {
            let round = attempt
                .begin_current_round(RequestId::new())
                .await
                .unwrap()
                .value;
            if expected_entries.is_empty() {
                let tool = round
                    .begin_provider_tool(
                        RequestId::new(),
                        ToolStart {
                            call_id: "ci_example".into(),
                            name: "code_execution".into(),
                            input: json!({}),
                        },
                    )
                    .await
                    .unwrap()
                    .value;
                tool.complete(
                    RequestId::new(),
                    ToolResult {
                        phase: ToolPhase::Succeeded,
                        value: json!({
                            "provider_metadata": hosted,
                            "summary":"The hosted code run completed",
                            "output_text":"Durable interpreter output",
                            "outcome_facts":{"exit_code":0},
                        }),
                    },
                )
                .await
                .unwrap();
            }
            for id in calls {
                let tool = round
                    .begin_tool(
                        RequestId::new(),
                        ToolStart {
                            call_id: id.into(),
                            name: "tools_list".into(),
                            input: json!({}),
                        },
                    )
                    .await
                    .unwrap()
                    .value;
                let result = json!({"round": round.id(), "tool_id":tool.id()});
                tool.complete(
                    RequestId::new(),
                    ToolResult {
                        phase: ToolPhase::Succeeded,
                        value: result,
                    },
                )
                .await
                .unwrap();
                expected_entries.push((round.id(), tool.id()));
            }
            let state = KernelProviderState::new(model.clone(), json!({}));
            round
                .finish(
                    RequestId::new(),
                    Some(serde_json::to_value(state).unwrap()),
                    true,
                )
                .await
                .unwrap();
        }

        let round = attempt
            .begin_current_round(RequestId::new())
            .await
            .unwrap()
            .value;
        let hydrator = KernelPromptHydrator::default();
        let prompt = hydrator
            .hydrate_conversation(
                &kernel.ports.reader,
                round.prompt().await.unwrap(),
                &model,
                false,
                None,
                (None, None),
            )
            .await
            .unwrap();
        let actual_entries = prompt
            .turns()
            .iter()
            .flat_map(|turn| &turn.parts)
            .filter_map(|part| {
                let CompletionInputPart::ToolResult { output_json, .. } = part else {
                    return None;
                };
                let response: Value = serde_json::from_str(output_json).unwrap();
                let facts = &response["result"];
                Some((
                    serde_json::from_value::<RoundId>(facts["round"].clone()).unwrap(),
                    serde_json::from_value::<agena_storage::kernel::ToolId>(
                        facts["tool_id"].clone(),
                    )
                    .unwrap(),
                ))
            })
            .collect::<Vec<_>>();
        assert_eq!(actual_entries, expected_entries);
        assert_eq!(
            prompt.turns()[1].provider_state.openai_reasoning_items,
            [hosted]
        );
        let [
            CompletionInputPart::ToolCall { id: first, .. },
            CompletionInputPart::ToolCall { id: second, .. },
            CompletionInputPart::ToolResult {
                tool_call_id: first_result,
                ..
            },
            CompletionInputPart::ToolResult {
                tool_call_id: second_result,
                ..
            },
        ] = prompt.turns()[1].parts.as_slice()
        else {
            panic!("expected a parallel batch")
        };
        assert_eq!([first, second], ["repeat", "parallel"]);
        assert_eq!([first_result, second_result], [first, second]);
        drop(prompt);

        let other = ModelRef::new_with_adapter("provider", "other", "model");
        let prompt = hydrator
            .hydrate(
                &kernel.ports.reader,
                round.prompt().await.unwrap(),
                &other,
                false,
            )
            .await
            .unwrap();
        assert!(
            prompt
                .turns()
                .iter()
                .all(|turn| turn.provider_state.is_empty())
        );
        let fallback = prompt
            .turns()
            .iter()
            .flat_map(|turn| &turn.parts)
            .find_map(|part| match part {
                CompletionInputPart::Text { text } => {
                    text.strip_prefix("[Historical provider tool outcome]\n")
                }
                _ => None,
            })
            .expect("the hosted tool remains visible after a route switch");
        let fallback: Value = serde_json::from_str(fallback).unwrap();
        assert_eq!(
            fallback,
            json!({"provider_tool":"code_execution","phase":"succeeded",
            "summary":"The hosted code run completed","output":"Durable interpreter output","facts":{"exit_code":0}})
        );
    }
}

#[cfg(test)]
mod message_source_tests {
    use super::*;
    use agena_domain::{
        ChannelRole, ConversationKind, LocalSurface, MessageAuthor, MessageOrigin, Platform,
        SystemAuthorKind,
    };

    #[test]
    fn local_operator_message_renders_the_full_block() {
        let author = MessageAuthor::instance_operator();
        let origin = MessageOrigin::local(LocalSurface::Web, "session-42");
        let block = message_source_block(Some(&author), Some(&origin)).unwrap();
        assert_eq!(
            block,
            "[Message source]\n\
             platform: local:web\n\
             conversation: session-42 (direct)\n\
             sender: instance_operator (instance_operator)\n\
             --- message ---\n"
        );
    }

    #[test]
    fn chat_message_renders_platform_conversation_thread_and_role() {
        let author =
            MessageAuthor::channel_member("u-7", ChannelRole::Operator, Some("Ann".into()));
        let origin = MessageOrigin {
            platform: Platform::chat("feishu", "app-1"),
            conversation: "oc_123".into(),
            kind: ConversationKind::Group,
            thread: Some("t-9".into()),
        };
        let block = message_source_block(Some(&author), Some(&origin)).unwrap();
        assert_eq!(
            block,
            "[Message source]\n\
             platform: chat:feishu/app-1\n\
             conversation: oc_123 (group)\n\
             thread: t-9\n\
             sender: Ann [id:u-7] (channel_member:operator)\n\
             --- message ---\n"
        );
    }

    #[test]
    fn system_author_falls_back_to_its_id_and_source_slug() {
        let author = MessageAuthor::system(SystemAuthorKind::Subagent);
        let block = message_source_block(Some(&author), None).unwrap();
        assert_eq!(
            block,
            "[Message source]\n\
             sender: system:subagent (system:subagent)\n\
             --- message ---\n"
        );
    }

    #[test]
    fn missing_identity_preserves_the_previous_prompt_shape() {
        assert_eq!(message_source_block(None, None), None);
        assert_eq!(message_source_line(None, None), None);
    }

    #[test]
    fn source_line_names_the_origin_and_sender() {
        let author = MessageAuthor::channel_member("u-7", ChannelRole::Member, Some("Ann".into()));
        let origin = MessageOrigin {
            platform: Platform::chat("telegram", "bot-1"),
            conversation: "chat-9".into(),
            kind: ConversationKind::Broadcast,
            thread: None,
        };
        assert_eq!(
            message_source_line(Some(&author), Some(&origin)).unwrap(),
            "source: chat:telegram/bot-1 conversation chat-9 (broadcast); sender: Ann [id:u-7] (channel_member:member)"
        );
    }

    #[test]
    fn sender_groups_are_structured_host_metadata_in_the_prompt() {
        let mut author =
            MessageAuthor::channel_member("u-7", ChannelRole::Member, Some("Ann".into()));
        author.group_ids = vec!["reviewers".into(), "developers".into()];
        let restored: MessageAuthor =
            serde_json::from_value(serde_json::to_value(&author).unwrap()).unwrap();
        assert_eq!(restored.group_ids, author.group_ids);
        assert_eq!(
            sender_label(&restored),
            "Ann [id:u-7] (channel_member:member) [groups:[\"reviewers\",\"developers\"]]"
        );
    }

    #[test]
    fn wrap_system_reminder_wraps_plain_text_and_avoids_double_wrapping() {
        assert_eq!(
            wrap_system_reminder("Session boundary reached."),
            "<system-reminder>\nSession boundary reached.\n</system-reminder>"
        );
        let already_wrapped = "<system-reminder>\nExisting notice.\n</system-reminder>";
        assert_eq!(wrap_system_reminder(already_wrapped), already_wrapped);
        let with_leading_ws = "  \n<system-reminder>\nExisting notice.\n</system-reminder>";
        assert_eq!(wrap_system_reminder(with_leading_ws), with_leading_ws);
    }
}
