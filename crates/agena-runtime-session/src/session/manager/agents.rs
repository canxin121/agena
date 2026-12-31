//! Durable agent identity, launch and completion. Plugins own no parallel registry.
use super::results_text::truncate;
use super::*;
use agena_domain::{AgentAssignment, AgentIsolation, AgentStatus};
use agena_plugin_host::sdk::host_api::{AgentHandle, AgentSpawnRequest};

mod messaging;
mod verification;
pub(in crate::session::manager) mod worktree;

#[cfg(test)]
mod tests;

/// Maximum number of concurrently active direct child agents per parent.
/// Terminal children keep their durable sessions (reuse with `agent.followup`)
/// but release their slot so a long-lived parent can delegate again.
pub(super) const MAX_ACTIVE_AGENTS_PER_PARENT: usize = 8;
/// The prompt agent roster is bounded to this many most recently updated peers.
const AGENT_ROSTER_LIMIT: usize = 16;
const MAX_DELEGATION_DEPTH: usize = 3;

struct AgentLaunch {
    parent_session_id: i64,
    launch_call_id: Option<i64>,
    name: String,
    prompt: String,
    profile: Option<String>,
    isolation: Option<AgentIsolation>,
    worktree_base: Option<String>,
    verification_commands: Vec<String>,
    selection: agena_domain::ModelSelectionConfig,
    timeout_ms: Option<u64>,
    max_tokens: Option<u64>,
    max_cost_microusd: Option<u64>,
    existing: Option<SessionId>,
}
struct PreparingAgent {
    child: SessionId,
    name: String,
    started: i64,
    origin: Option<EntryId>,
    activity: Option<ActivityHandle>,
}
struct AgentSettlement {
    child: SessionId,
    name: String,
    started: i64,
    timed_out: bool,
    control: Arc<RunControl>,
    activity: Option<ActivityHandle>,
    execution: ExecutionId,
    generation: AttemptGeneration,
    origin: Option<EntryId>,
}

pub(super) struct PendingAgentSettlement {
    started: i64,
    execution: ExecutionId,
    generation: AttemptGeneration,
    done: Arc<Notify>,
}

/// The registration describes only an actually owned settlement task. Dropping
/// that task, including unwinding it, must release any successor waiting on it.
struct AgentSettlementRegistration {
    pending: Arc<StdMutex<HashMap<SessionId, PendingAgentSettlement>>>,
    child: SessionId,
    started: i64,
    execution: ExecutionId,
    done: Arc<Notify>,
}

impl Drop for AgentSettlementRegistration {
    fn drop(&mut self) {
        let mut pending = self.pending.lock().unwrap_or_else(|p| p.into_inner());
        if pending
            .get(&self.child)
            .is_some_and(|entry| entry.started == self.started && entry.execution == self.execution)
        {
            pending.remove(&self.child);
        }
        self.done.notify_waiters();
    }
}

pub(super) struct IndependentAgentRun {
    name: String,
    started: i64,
    origin: Option<EntryId>,
    generation: AttemptGeneration,
    pub(super) limits: AgentExecutionLimits,
}

impl SessionManager {
    /// Spawns a delegated child subagent session under a parent session and starts its execution.
    pub async fn spawn_agent(
        &self,
        caller: i64,
        call: Option<i64>,
        request: AgentSpawnRequest,
    ) -> Result<AgentHandle, AppError> {
        let selection = request.selection.unwrap_or_default();
        self.launch_agent(AgentLaunch {
            parent_session_id: caller,
            launch_call_id: call,
            name: request.name,
            prompt: request.prompt,
            profile: request.profile,
            isolation: request.isolation,
            worktree_base: request.worktree_base,
            verification_commands: request.verification_commands,
            selection: agena_domain::ModelSelectionConfig {
                provider: selection.provider,
                adapter: selection.adapter,
                model: selection.model,
                thinking_mode: selection.thinking_mode,
                speed_mode: selection.speed_mode,
                verbosity: selection.verbosity,
                parallel_tool_calls: selection.parallel_tool_calls,
            },
            timeout_ms: request.timeout_ms,
            max_tokens: request.max_tokens,
            max_cost_microusd: request.max_cost_microusd,
            existing: None,
        })
        .await
    }
    /// The kernel interrupts provider attempts and external activities on open.
    /// Complete the corresponding agent state and reliable parent handoff.
    pub async fn reconcile_background_agents(&self, limit: usize) -> Result<usize, AppError> {
        let mut before = None;
        let mut reconciled = 0;
        loop {
            let page = persist(|| {
                self.kernel().reader.query_summaries(SummaryQuery {
                    workspace_id: None,
                    agents_only: true,
                    before,
                    limit: limit.clamp(1, 128),
                    ..Default::default()
                })
            })
            .await
            .map_err(kernel_error)?;
            for summary in &page.sessions {
                let _preparation = self.agent_preparation.lock().await;
                let configuration = persist(|| self.kernel().reader.configuration(summary.id))
                    .await
                    .map_err(kernel_error)?;
                let Some(agent) = configuration.agent.clone() else {
                    continue;
                };
                // The kernel fences interrupted work before the runtime is
                // published. A current Running identity may be preparing or
                // settling; guessing from an empty execution list races both.
                if agent.status != AgentStatus::Interrupted {
                    continue;
                }
                let active =
                    persist(|| self.kernel().reader.active_executions(summary.id, None, 1))
                        .await
                        .map_err(kernel_error)?;
                if !active.executions.is_empty() {
                    continue;
                }
                if let Some(parent) = configuration.parent_session_id {
                    let payload = serde_json::json!({"kind":"agent_result","message_id":agent.origin_message_id.map(EntryId::get),"name":agent.name,"agent_id":summary.id.get(),"status":"interrupted","text":format!("Agent '{}' was interrupted before its result was delivered. Use agent.followup with explicit recovery instructions.",agent.name)});
                    let key = format!(
                        "agent-recovered:{}:{}",
                        summary.id.get(),
                        agent.started_at_ms.unwrap_or_default()
                    );
                    let request = request_key("agent-recovery-delivery", &key);
                    persist(|| {
                        self.kernel().executor.deliver(
                            request,
                            parent,
                            key.clone(),
                            payload.clone(),
                        )
                    })
                    .await
                    .map_err(kernel_error)?;
                    let manager = self.clone();
                    let parent_id = parent.get();
                    tokio::spawn(async move {
                        if let Err(error) = manager.wake_session_deliveries(parent_id).await {
                            tracing::debug!(session_id = parent_id, %error, "deferred interrupted agent recovery wakeup");
                        }
                    });
                    reconciled += 1;
                }
            }
            if !page.has_more {
                break;
            }
            before = page.next;
        }
        Ok(reconciled)
    }

    /// Counts direct child agents that are still active (`Created` or
    /// `Running`). Terminal children remain addressable with `agent.followup`
    /// but release their delegation slot; a long-lived parent can therefore
    /// keep spawning new children after earlier ones finish. The list is
    /// paged because historical terminal children accumulate over the
    /// lifetime of a parent session.
    async fn active_agent_children_count(
        &self,
        parent: SessionId,
        exclude: Option<SessionId>,
    ) -> Result<usize, AppError> {
        let mut before = None;
        let mut active = 0usize;
        loop {
            let page = self
                .kernel()
                .reader
                .query_summaries(SummaryQuery {
                    parent_id: Some(parent),
                    agents_only: true,
                    before,
                    limit: 200,
                    ..Default::default()
                })
                .await
                .map_err(kernel_error)?;
            active += page
                .sessions
                .iter()
                .filter(|member| {
                    exclude != Some(member.id)
                        && matches!(
                            member.agent_status,
                            Some(AgentStatus::Running | AgentStatus::Created)
                        )
                })
                .count();
            if !page.has_more {
                break;
            }
            before = page.next;
            if before.is_none() {
                break;
            }
        }
        Ok(active)
    }

    async fn launch_agent(&self, request: AgentLaunch) -> Result<AgentHandle, AppError> {
        let manager = self.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let preparation = StdMutex::new(None);
            let result = manager.launch_agent_inner(request, &preparation).await;
            if let Err(error) = &result {
                let pending = preparation.lock().unwrap_or_else(|p| p.into_inner()).take();
                if let Some(pending) = pending
                    && let Err(settle) = manager
                        .fail_agent_preparation(pending, error.failure())
                        .await
                {
                    tracing::error!(%settle,"agent launch failure could not be settled");
                }
            }
            let _ = tx.send(result);
        });
        rx.await
            .map_err(|_| AppError::Internal("agent preparation supervisor stopped".into()))?
    }
    async fn launch_agent_inner(
        &self,
        request: AgentLaunch,
        preparing: &StdMutex<Option<PreparingAgent>>,
    ) -> Result<AgentHandle, AppError> {
        if request.name.trim().is_empty() || request.prompt.trim().is_empty() {
            return Err(AppError::Config(
                "agent name and prompt must not be empty".into(),
            ));
        }
        if request.timeout_ms == Some(0)
            || request.max_tokens == Some(0)
            || request.max_cost_microusd == Some(0)
        {
            return Err(AppError::Config(
                "agent budgets and timeout must be greater than zero".into(),
            ));
        }
        if request.prompt.len() > 512 * 1024 {
            return Err(AppError::Config(
                "agent prompt exceeds its byte budget".into(),
            ));
        }
        let permit = self.reserve_execution()?;
        let settlement = self
            .agent_settlements
            .clone()
            .try_acquire_owned()
            .map_err(|_| AppError::Config("the agent settlement queue is full".into()))?;
        let launch = match request.launch_call_id {
            Some(call) => Some(self.live_tool(request.parent_session_id, call)?),
            None => None,
        };
        let state = match &launch {
            Some((_, control)) => control.state.clone(),
            None => {
                self.state_for_session(session_id(request.parent_session_id)?)
                    .await?
            }
        };
        let parent = self
            .get_session_with_state(request.parent_session_id, Some(state.clone()))
            .await?;
        let name = request.name.trim().to_owned();
        if name.is_empty()
            || name == "parent"
            || name == "self"
            || name.bytes().all(|b| b.is_ascii_digit())
            || name.len() > 64
            || !name
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
        {
            return Err(AppError::Config(
                "agent name must contain 1–64 lowercase letters, digits or underscores".into(),
            ));
        }
        let mut denials = parent.execution.capability_denied_tool_names.clone();
        let selected = request.selection;
        let explicit_selection = ExecutionSelection {
            provider: selected.provider,
            adapter: selected.adapter,
            model: selected.model,
            thinking_mode: selected.thinking_mode,
            speed_mode: selected.speed_mode,
            verbosity: selected.verbosity,
            parallel_tool_calls: selected.parallel_tool_calls,
            ..Default::default()
        };
        let parent_configuration = self
            .kernel()
            .reader
            .configuration(session_id(parent.id)?)
            .await
            .map_err(kernel_error)?;
        let max_depth = state
            .config
            .subagent_budget
            .as_ref()
            .and_then(|budget| budget.max_delegation_depth)
            .unwrap_or(MAX_DELEGATION_DEPTH)
            .clamp(1, 8);
        let depth = self
            .delegation_depth(&parent_configuration, max_depth)
            .await?;
        if depth >= max_depth {
            return Err(AppError::Config(format!(
                "agents can delegate up to {max_depth} levels below the main session"
            )));
        }
        if depth + 1 == max_depth {
            denials.extend(agent_tool_names("spawn"));
        }
        let origin = match &launch {
            Some((_, control)) => Some(
                self.kernel()
                    .reader
                    .execution(control.session, control.execution)
                    .await
                    .map_err(kernel_error)?
                    .message_id,
            ),
            None if parent.execution.channel_authority.is_some() => {
                let parent_id = session_id(parent.id)?;
                let execution = self.running_execution(parent_id).await?.ok_or_else(|| {
                    AppError::Config(
                        "channel agent launch requires an active originating execution".into(),
                    )
                })?;
                Some(
                    self.kernel()
                        .reader
                        .execution(parent_id, execution)
                        .await
                        .map_err(kernel_error)?
                        .message_id,
                )
            }
            None => self.latest_origin_message(session_id(parent.id)?).await?,
        };
        let preparation = self.agent_preparation.lock().await;
        let parent_session_id = session_id(parent.id)?;
        let existing = request.existing;
        if existing.is_none()
            && self
                .kernel()
                .reader
                .find_agent(parent_session_id, &name)
                .await
                .map_err(kernel_error)?
                .is_some()
        {
            return Err(AppError::Config(
                "agent name already exists; use agent.followup".into(),
            ));
        }
        match self
            .check_session_tree_budget(parent_session_id, &state.config)
            .await
        {
            super::tree_budget::SessionTreeBudgetDecision::Allow => {}
            super::tree_budget::SessionTreeBudgetDecision::Block(reason)
            | super::tree_budget::SessionTreeBudgetDecision::Pause { reason, .. } => {
                return Err(AppError::AgentBudgetExceeded(reason));
            }
        }
        if let Some((cap, reason)) = self
            .subagent_concurrency_limit(parent_session_id, &state.config)
            .await
            && self
                .active_agent_children_count(parent_session_id, existing)
                .await?
                >= cap
        {
            return Err(AppError::Config(reason));
        }
        let existing_configuration = if let Some(id) = existing {
            let configuration = self
                .kernel()
                .reader
                .configuration(id)
                .await
                .map_err(kernel_error)?;
            if configuration
                .agent
                .as_ref()
                .is_some_and(|a| a.status == AgentStatus::Running)
                || self.is_run_active(id.get()).await
            {
                return Err(AppError::ExecutionAlreadyActive(id.get()));
            }
            Some((*configuration).clone())
        } else {
            None
        };
        let previous_started = existing_configuration
            .as_ref()
            .and_then(|configuration| configuration.agent.as_ref())
            .and_then(|agent| agent.started_at_ms);
        let now = Utc::now()
            .timestamp_millis()
            .max(previous_started.unwrap_or(i64::MIN).saturating_add(1));
        let profile = match &existing_configuration {
            Some(configuration) => configuration.profile.clone(),
            None => Some(resolve_subagent_profile_name(
                &state.config,
                request.profile.as_deref(),
            )?),
        };
        let effective_profile = state
            .config
            .effective_profile_name(
                profile.as_deref(),
                agena_domain::SessionRelationKind::Subagent,
            )
            .to_owned();
        let resolved_profile = state
            .config
            .resolve_session_profile(
                profile.as_deref(),
                agena_domain::SessionRelationKind::Subagent,
            )
            .map_err(AppError::Config)?;
        let mut worktree_plan = None;
        let assignment = if let Some(previous) = &existing_configuration {
            previous
                .agent
                .as_ref()
                .ok_or_else(|| AppError::Config("target has no agent identity".into()))?
                .assignment
                .clone()
        } else {
            let verification_commands =
                verification::validate_commands(request.verification_commands)?;
            let isolation = request.isolation.unwrap_or(resolved_profile.isolation);
            if resolved_profile.read_only
                && (isolation == AgentIsolation::Worktree || !verification_commands.is_empty())
            {
                return Err(AppError::Config(format!(
                    "read-only agent profile `{effective_profile}` uses a shared checkout and permits read-only tools only"
                )));
            }
            if isolation == AgentIsolation::Worktree {
                if parent.execution.channel_authority.is_some() || parent.workspace_id.is_none() {
                    return Err(AppError::Config(
                        "worktree isolation requires a project session outside an external channel; use isolation: shared here".into(),
                    ));
                }
                let source = parent
                    .effective_workspace_root()
                    .ok_or_else(|| {
                        AppError::Config("worktree isolation requires a Git checkout".into())
                    })?
                    .to_path_buf();
                let revision = worktree::revision(request.worktree_base)?;
                let snapshot = self
                    .agent_worktree_permissions(parent.id, &state.executor, &parent.execution)
                    .await?;
                let (worktree, snapshot, ceiling) = tokio::task::spawn_blocking(move || {
                    let (worktree, ceiling) = worktree::prepare(&source, &revision, &snapshot)?;
                    Ok::<_, AppError>((worktree, snapshot, ceiling))
                })
                .await
                .map_err(|error| AppError::internal_error(&error))??;
                let assignment = AgentAssignment {
                    worktree: Some(worktree),
                    verification_commands,
                };
                worktree_plan = Some((snapshot, ceiling));
                assignment
            } else {
                if request.worktree_base.is_some() {
                    return Err(AppError::Config(
                        "worktree_base requires worktree isolation".into(),
                    ));
                }
                AgentAssignment {
                    worktree: None,
                    verification_commands,
                }
            }
        };
        let mut parent_selection = parent.execution.selection.clone();
        if let Some((_, control)) = &launch {
            parent_selection = parent_selection.overlay_with_cascade(&ExecutionSelection {
                provider: Some(control.model.provider_id.to_string()),
                adapter: control.model.adapter_id.as_ref().map(ToString::to_string),
                model: Some(control.model.model_id.to_string()),
                ..Default::default()
            });
        }
        let selection_defaults = existing_configuration
            .as_ref()
            .map(|configuration| configuration.selection_defaults.clone())
            .unwrap_or(parent_selection);
        let selected = if let Some(id) = existing {
            self.kernel()
                .reader
                .metadata(id)
                .await
                .map_err(kernel_error)?
                .selection
                .clone()
                .unwrap_or_default()
                .overlay_with_cascade(&explicit_selection)
        } else {
            explicit_selection.clone()
        };
        let agent = SessionAgentConfiguration {
            origin_message_id: origin,
            name: name.clone(),
            status: AgentStatus::Running,
            started_at_ms: Some(now),
            finished_at_ms: None,
            failure: None,
            limits: AgentExecutionLimits {
                timeout_ms: request.timeout_ms,
                max_tokens: request.max_tokens,
                max_cost_microusd: request.max_cost_microusd,
            },
            assignment: assignment.clone(),
        };
        let external_agent = resolved_profile.runtime.external_agent().cloned();
        let external_agent_selection = resolved_profile
            .runtime
            .acp_options()
            .cloned()
            .unwrap_or_default();
        let mut options = if let Some(external) = external_agent.clone() {
            self.resolve_external_agent(&external)?;
            SessionRunOptions::for_external_agent(external)
        } else {
            let mut selection_configuration = existing_configuration.clone().unwrap_or_default();
            selection_configuration.profile = profile.clone();
            selection_configuration.selection_defaults = selection_defaults.clone();
            selection_configuration.relation_kind = agena_domain::SessionRelationKind::Subagent;
            selection_configuration.agent = Some(agent.clone());
            let selection = state
                .config
                .session_selection(&selection_configuration, &selected)
                .map_err(AppError::Config)?;
            let mut options = self.options_for_selection_with_state(&selection, &state)?;
            options.selection_override = Some(selected);
            options
        };
        let child = match existing {
            Some(id) => {
                let mut previous = existing_configuration.expect("existing child configuration");
                if previous.channel_authority != parent.execution.channel_authority {
                    return Err(AppError::Config(
                        "a child from a different channel authority cannot be reused".into(),
                    ));
                }
                previous.permission_ceiling_layers =
                    super::permission_config::delegated_permission_ceiling_layers(
                        &parent_configuration,
                        &parent.execution.effective_permission,
                        &previous.permission_ceiling,
                        previous.permission_ceiling_layers,
                    )?;
                if let Some(info) = assignment.worktree.clone() {
                    let snapshot = self
                        .agent_worktree_permissions(parent.id, &state.executor, &parent.execution)
                        .await?;
                    let ceiling = worktree::followup_policy(info, snapshot).await?;
                    super::permission_config::append_permission_ceiling_layer(
                        &previous.permission_ceiling,
                        &mut previous.permission_ceiling_layers,
                        &ceiling,
                    )?;
                }
                self.validate_session_permission_configuration_with_state(
                    parent.workspace_id,
                    &previous,
                    &state,
                )
                .await?;
                // Existing capability denials are immutable on disk. The
                // execution projection handles the legacy delegation bundle.
                denials.extend(previous.capability_denied_tool_names);
                let change = SessionConfigurationChange {
                    agent: Some(Some(agent.clone())),
                    message_queue_paused: Some(false),
                    capability_denied_tool_names: Some(denials.clone()),
                    permission_ceiling_layers: Some(previous.permission_ceiling_layers),
                    ..Default::default()
                };
                let command = RequestId::new();
                persist(|| {
                    self.kernel()
                        .sessions
                        .configure(command, id, change.clone())
                })
                .await
                .map_err(kernel_error)?;
                id
            }
            None => {
                let command = RequestId::new();
                let permission_ceiling = if parent.execution.permission_ceiling.is_empty() {
                    parent.execution.effective_permission.clone()
                } else {
                    parent.execution.permission_ceiling.clone()
                };
                let mut permission_ceiling_layers =
                    super::permission_config::delegated_permission_ceiling_layers(
                        &parent_configuration,
                        &parent.execution.effective_permission,
                        &permission_ceiling,
                        Vec::new(),
                    )?;
                // The selected role is a delegation boundary as well as a
                // default. Broad parent/global overrides cannot expand it.
                super::permission_config::append_permission_ceiling_layer(
                    &permission_ceiling,
                    &mut permission_ceiling_layers,
                    &resolved_profile.permission,
                )?;
                if let Some(ceiling) = resolved_profile.read_only_ceiling() {
                    super::permission_config::append_permission_ceiling_layer(
                        &permission_ceiling,
                        &mut permission_ceiling_layers,
                        &ceiling,
                    )?;
                }
                if let Some((_, ceiling)) = &worktree_plan {
                    super::permission_config::append_permission_ceiling_layer(
                        &permission_ceiling,
                        &mut permission_ceiling_layers,
                        ceiling,
                    )?;
                }
                let configuration = SessionConfiguration {
                    parent_session_id: Some(session_id(parent.id)?),
                    relation_kind: agena_domain::SessionRelationKind::Subagent,
                    external_agent: external_agent.clone(),
                    external_agent_selection: external_agent_selection.clone(),
                    profile: profile.clone(),
                    selection_defaults,
                    permission: Default::default(),
                    // Freeze both the current effective policy and every
                    // inherited boundary as independent intersections.
                    permission_ceiling,
                    permission_ceiling_layers,
                    channel_authority: parent.execution.channel_authority.clone(),
                    capability_denied_tool_names: denials.clone(),
                    effective_workspace_root: assignment
                        .worktree
                        .as_ref()
                        .map(|info| info.path.clone())
                        .or_else(|| parent.execution.effective_workspace_root.clone()),
                    agent: Some(agent.clone()),
                    ..Default::default()
                };
                self.validate_session_permission_configuration_with_state(
                    parent.workspace_id,
                    &configuration,
                    &state,
                )
                .await?;
                persist(|| async {
                    match parent.workspace_id {
                        Some(workspace) => {
                            self.kernel()
                                .sessions
                                .create_configured(
                                    command,
                                    workspace,
                                    request.name.trim().into(),
                                    configuration.clone(),
                                )
                                .await
                        }
                        None => {
                            self.kernel()
                                .sessions
                                .create_global(
                                    command,
                                    request.name.trim().into(),
                                    configuration.clone(),
                                )
                                .await
                        }
                    }
                })
                .await
                .map_err(kernel_error)?
                .value
                .id
            }
        };
        *preparing.lock().unwrap_or_else(|p| p.into_inner()) = Some(PreparingAgent {
            child,
            name: name.clone(),
            started: now,
            origin,
            activity: None,
        });
        state
            .executor
            .plugin_manager()
            .dispatch_subagent_start(agena_plugin_host::SubagentStartInput {
                session_id: request.parent_session_id,
                child_session_id: child.get(),
                name: name.clone(),
                profile: Some(effective_profile.clone()),
                profile_read_only: resolved_profile.read_only,
            })
            .await
            .map_err(|error| AppError::Config(error.diagnostic_message().to_owned()))?;
        if let Some(info) = assignment.worktree.clone() {
            if let Some((snapshot, _)) = worktree_plan {
                tokio::task::spawn_blocking(move || worktree::create(&info, &snapshot))
                    .await
                    .map_err(|error| AppError::internal_error(&error))??;
            } else {
                worktree::verify_async(info).await?;
            }
        }
        self.persist_submission_selection(child.get(), options.clone())
            .await?;
        self.prepare_options_with_state(child, &mut options, &state)
            .await?;
        let activity = match launch {
            Some((tool, _)) => {
                let activity_request = RequestId::new();
                let mut label = format!("Agent {name}");
                truncate(&mut label, 1024);
                let start = BackgroundActivityStart {
                    kind: BackgroundActivityKind::Agent,
                    label,
                };
                Some(
                    persist(|| tool.begin_activity(activity_request, start.clone()))
                        .await
                        .map_err(kernel_error)?
                        .value,
                )
            }
            None => None,
        };
        if let Some(pending) = preparing.lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
            pending.activity = activity.clone();
        }
        // No child provider is polled before its durable configuration and
        // launch intent have committed. An uncertain send retains its identity.
        let document = ComposerDocument(vec![ComposerNode::Text {
            text: request.prompt,
        }]);
        let command = RequestId::new();
        let execution = persist(|| {
            self.kernel()
                .sessions
                .send(command, child, document.clone())
        })
        .await
        .map_err(kernel_error)?
        .value;
        let execution_id = execution.id;
        let generation = execution.generation;
        let registration = self.register_agent_settlement(child, now, execution_id, generation);
        let control = self
            .supervise_with_budget_and_state(
                execution,
                options.clone(),
                false,
                permit,
                Some(AgentBudget {
                    max_tokens: request.max_tokens,
                    max_cost_microusd: request.max_cost_microusd,
                }),
                state.clone(),
            )
            .await?;
        preparing.lock().unwrap_or_else(|p| p.into_inner()).take();
        drop(preparation);
        let manager = self.clone();
        let agent_name = name.clone();
        let timeout = request.timeout_ms;
        tokio::spawn(async move {
            let _registration = registration;
            let _settlement = settlement;
            let wait = async {
                loop {
                    let notified = control.done.notified();
                    if control.settled.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    notified.await;
                }
            };
            let timed_out = match timeout {
                Some(ms) => tokio::time::timeout(Duration::from_millis(ms), wait)
                    .await
                    .is_err(),
                None => {
                    wait.await;
                    false
                }
            };
            if timed_out {
                let _ = manager
                    .cancel_execution_with_outcome(child.get(), execution_id)
                    .await;
                loop {
                    let notified = control.done.notified();
                    if control.settled.load(std::sync::atomic::Ordering::Acquire) {
                        break;
                    }
                    notified.await;
                }
            }
            let result = manager
                .settle_agent(AgentSettlement {
                    child,
                    name: agent_name,
                    started: now,
                    timed_out,
                    control,
                    activity,
                    execution: execution_id,
                    generation,
                    origin,
                })
                .await;
            if let Err(error) = result {
                tracing::error!(%error, agent_id = child.get(), "agent settlement failed");
            }
        });
        Ok(AgentHandle {
            agent_id: child.get(),
            name,
            profile: Some(effective_profile),
            worktree: assignment.worktree,
            status: AgentStatus::Running,
        })
    }

    pub(super) fn has_pending_agent_settlement(
        &self,
        child: SessionId,
        execution: ExecutionId,
        generation: AttemptGeneration,
    ) -> bool {
        self.pending_agent_settlements
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&child)
            .is_some_and(|pending| {
                pending.execution == execution && pending.generation == generation
            })
    }

    async fn delegation_depth(
        &self,
        configuration: &SessionConfiguration,
        limit: usize,
    ) -> Result<usize, AppError> {
        let mut parent = configuration.parent_session_id;
        let mut delegated = configuration.relation_kind.is_subagent();
        let mut depth = 0;
        while delegated && depth < limit {
            depth += 1;
            let id = parent.ok_or_else(|| AppError::Config("agent has no parent".into()))?;
            let configuration = self
                .kernel()
                .reader
                .configuration(id)
                .await
                .map_err(kernel_error)?;
            delegated = configuration.relation_kind.is_subagent();
            parent = configuration.parent_session_id;
        }
        Ok(depth)
    }

    fn register_agent_settlement(
        &self,
        child: SessionId,
        started: i64,
        execution: ExecutionId,
        generation: AttemptGeneration,
    ) -> AgentSettlementRegistration {
        let done = Arc::new(Notify::new());
        self.pending_agent_settlements
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(
                child,
                PendingAgentSettlement {
                    started,
                    execution,
                    generation,
                    done: done.clone(),
                },
            );
        AgentSettlementRegistration {
            pending: self.pending_agent_settlements.clone(),
            child,
            started,
            execution,
            done,
        }
    }

    /// Direct user turns and continuations retain a subagent's identity and
    /// limits. Called after this execution is claimed, so no older attempt can
    /// still run. Only an exact, live settlement owner can delay the new turn.
    pub(super) async fn begin_independent_agent_run(
        &self,
        control: &RunControl,
        generation: AttemptGeneration,
    ) -> Result<Option<IndependentAgentRun>, AppError> {
        loop {
            let preparation = self.agent_preparation.lock().await;
            let configuration = persist(|| self.kernel().reader.configuration(control.session))
                .await
                .map_err(kernel_error)?;
            if !configuration.relation_kind.is_subagent() {
                return Ok(None);
            }
            let Some(mut agent) = configuration.agent.clone() else {
                return Err(AppError::Config(
                    "subagent session has no agent identity".into(),
                ));
            };
            let pending = {
                let settlements = self
                    .pending_agent_settlements
                    .lock()
                    .unwrap_or_else(|p| p.into_inner());
                settlements
                    .get(&control.session)
                    .filter(|pending| {
                        pending.execution != control.execution
                            && Some(pending.started) == agent.started_at_ms
                    })
                    .map(|pending| {
                        let mut notified = Box::pin(pending.done.clone().notified_owned());
                        // Registration and removal use this same mutex, so a
                        // finishing or aborted owner cannot lose this wakeup.
                        notified.as_mut().enable();
                        notified
                    })
            };
            if let Some(notified) = pending {
                drop(preparation);
                tokio::select! {
                    _ = control.cancel.cancelled() => return Err(AppError::Cancelled),
                    _ = notified => {}
                }
                continue;
            }
            if let Some(info) = agent.assignment.worktree.clone() {
                worktree::verify_async(info).await?;
            }
            let started = Utc::now()
                .timestamp_millis()
                .max(agent.started_at_ms.unwrap_or(i64::MIN).saturating_add(1));
            // Resolve fallible routing reads before publishing Running. Once
            // committed, return its settlement identity without another await.
            let origin = agent.origin_message_id;
            agent.status = AgentStatus::Running;
            agent.started_at_ms = Some(started);
            agent.finished_at_ms = None;
            agent.failure = None;
            let command = RequestId::new();
            persist(|| {
                self.kernel().sessions.configure(
                    command,
                    control.session,
                    SessionConfigurationChange {
                        agent: Some(Some(agent.clone())),
                        ..Default::default()
                    },
                )
            })
            .await
            .map_err(kernel_error)?;
            return Ok(Some(IndependentAgentRun {
                name: agent.name,
                started,
                origin,
                generation,
                limits: agent.limits,
            }));
        }
    }

    pub(super) async fn finish_independent_agent_run(
        &self,
        control: &Arc<RunControl>,
        agent: Option<IndependentAgentRun>,
        timed_out: bool,
        result: &Result<(), AppError>,
    ) -> Result<(), AppError> {
        let Some(agent) = agent else {
            return Ok(());
        };
        if let Err(error) = result
            && !matches!(error, AppError::Cancelled)
        {
            *control.failure.lock().unwrap_or_else(|p| p.into_inner()) = Some(error.failure());
        }
        self.settle_agent(AgentSettlement {
            child: control.session,
            name: agent.name,
            started: agent.started,
            timed_out,
            control: control.clone(),
            activity: None,
            execution: control.execution,
            generation: agent.generation,
            origin: agent.origin,
        })
        .await
    }

    /// Retrying reuses an execution ID with a new generation. Keep a terminal
    /// attempt's small settlement window intact before admitting that retry.
    /// Running/queued work still goes through the ordinary conflict check.
    pub(super) async fn wait_terminal_agent_settlement(
        &self,
        session: SessionId,
    ) -> Result<(), AppError> {
        let configuration = self
            .kernel()
            .reader
            .configuration(session)
            .await
            .map_err(kernel_error)?;
        if !configuration.relation_kind.is_subagent() {
            return Ok(());
        }
        'settlement: loop {
            let controls = self
                .active
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .values()
                .filter(|run| run.session == session)
                .cloned()
                .collect::<Vec<_>>();
            for control in controls {
                let execution = self
                    .kernel()
                    .reader
                    .execution(session, control.execution)
                    .await
                    .map_err(kernel_error)?;
                if execution.phase.is_terminal() {
                    tokio::select! {
                        _ = self.shutdown.cancelled() => return Err(AppError::Cancelled),
                        _ = control.wait_settled() => {}
                    }
                    continue 'settlement;
                }
            }
            let pending = self
                .pending_agent_settlements
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&session)
                .map(|pending| {
                    let mut notified = Box::pin(pending.done.clone().notified_owned());
                    notified.as_mut().enable();
                    (pending.execution, notified)
                });
            let Some((execution, notified)) = pending else {
                return Ok(());
            };
            let execution = self
                .kernel()
                .reader
                .execution(session, execution)
                .await
                .map_err(kernel_error)?;
            if !execution.phase.is_terminal() {
                return Ok(());
            }
            tokio::select! {
                _ = self.shutdown.cancelled() => return Err(AppError::Cancelled),
                _ = notified => {}
            }
        }
    }

    async fn settle_agent(&self, settlement: AgentSettlement) -> Result<(), AppError> {
        let AgentSettlement {
            child,
            name,
            started,
            timed_out,
            control,
            activity,
            execution,
            generation,
            origin,
        } = settlement;
        let _preparation = self.agent_preparation.lock().await;
        let view = persist(|| self.kernel().reader.execution(child, execution))
            .await
            .map_err(kernel_error)?;
        if view.generation != generation || !view.phase.is_terminal() {
            return Err(AppError::Internal(
                "agent settlement no longer owns the terminal attempt".into(),
            ));
        }
        let status = if timed_out {
            AgentStatus::TimedOut
        } else {
            match view.phase {
                ExecutionPhase::Succeeded => AgentStatus::Completed,
                ExecutionPhase::Cancelled => AgentStatus::Cancelled,
                ExecutionPhase::Interrupted => AgentStatus::Interrupted,
                _ => AgentStatus::Failed,
            }
        };
        let mut failure = control
            .failure
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if timed_out {
            let mut timeout = AppError::Cancelled.failure();
            timeout.category = agena_failure::FailureCategory::Timeout;
            timeout.user.fallback = "The agent reached its execution time limit.".into();
            failure = Some(timeout);
        }
        let finished = Utc::now().timestamp_millis().max(started);
        let configuration = self
            .kernel()
            .reader
            .configuration(child)
            .await
            .map_err(kernel_error)?;
        let parent_session_id = configuration.parent_session_id.map(SessionId::get);
        let mut agent = configuration
            .agent
            .clone()
            .ok_or_else(|| AppError::Internal("agent settlement has no identity".into()))?;
        agent.origin_message_id = origin;
        agent.status = status;
        agent.started_at_ms = Some(started);
        agent.finished_at_ms = Some(finished);
        agent.failure = failure.clone();
        let reply = self
            .final_text_for(child, Some(execution), 48 * 1024)
            .await?;
        let mut text = format!("Agent {} ({}) {}:", name, child.get(), status.as_ref());
        // The notification body is the only part of this payload the parent
        // model reads (structured extras stay out of provider input), so a
        // failure must name its cause here or the parent sees only a bare
        // "failed" and cannot tell a transport failure from a wrong tool call.
        if let Some(failure) = &failure
            && matches!(status, AgentStatus::Failed | AgentStatus::TimedOut)
        {
            text.push_str(&format!(
                "\nReason: {} ({})",
                failure.user.fallback, failure.code
            ));
        }
        text.push_str("\nTo continue this child later, reuse its existing session with agent.followup instead of spawning a new agent.");
        let mut value = serde_json::json!({
            "kind": "agent_result", "message_id": origin.map(EntryId::get),
            "agent_id": child.get(), "name": name, "run_id": execution.to_string(),
            "attempt_generation": generation.get(), "status": status, "failure": failure,
        });
        let checks = self.verification_checks(child, execution, generation, &agent.assignment)
            .await.unwrap_or_else(|error| {
                tracing::warn!(%error, agent_id = child.get(), "could not read agent verification results");
                verification::blocked(&agent.assignment, "could not read recorded outcomes")
            });
        if !checks.is_empty() {
            text.push_str("\n\nVerification from recorded shell results\n");
            text.push_str(
                &checks
                    .iter()
                    .map(verification::Check::display)
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
            value["verification"] = serde_json::to_value(&checks)?;
        }
        if let Some(info) = agent.assignment.worktree.clone() {
            value["worktree"] = serde_json::to_value(&info)?;
            let summary = async {
                let state = &control.state;
                let context = self.execution_context_with_state(child, state).await?;
                let snapshot = self.agent_worktree_permissions(child.get(), &state.executor, &context).await?;
                tokio::task::spawn_blocking(move || worktree::describe(&info, &snapshot))
                    .await.map_err(|error| AppError::internal_error(&error))?
            }.await.unwrap_or_else(|error| {
                tracing::warn!(%error, agent_id = child.get(), "could not read agent worktree status");
                "Git worktree status unavailable.".into()
            });
            text.push_str("\n\n");
            text.push_str(&summary);
            value["worktree_summary"] = summary.into();
        }
        text.push('\n');
        text.push_str(reply.as_deref().unwrap_or_default());
        value["text"] = text.into();
        let value = bounded_agent_payload(value)?;
        if let Some(activity) = activity {
            let command = RequestId::new();
            let outcome = match status {
                AgentStatus::Completed => BackgroundActivityOutcome::Succeeded {
                    value: value.clone(),
                },
                AgentStatus::Cancelled => BackgroundActivityOutcome::Stopped,
                AgentStatus::Interrupted => BackgroundActivityOutcome::Interrupted {
                    diagnostic: "child execution was interrupted".into(),
                },
                _ => BackgroundActivityOutcome::Failed {
                    diagnostic: bounded_diagnostic(
                        failure
                            .as_ref()
                            .map(|f| f.user.fallback.clone())
                            .unwrap_or_else(|| "child agent did not complete".into()),
                    ),
                },
            };
            persist(|| activity.end(command, outcome.clone()))
                .await
                .map_err(kernel_error)?;
        }
        let run_key = format!("{execution}:{}", view.generation.get());
        let command = request_key("agent-completed", &run_key);
        persist(|| {
            self.kernel().sessions.finish_agent(
                command,
                child,
                agent.clone(),
                format!("agent:{run_key}"),
                value.clone(),
            )
        })
        .await
        .map_err(kernel_error)?;
        if let Some(parent) = parent_session_id {
            self.state_for_session(session_id(parent)?)
                .await?
                .executor
                .plugin_manager()
                .broadcast_subagent_stop(agena_plugin_host::SubagentStopInput {
                    session_id: parent,
                    child_session_id: child.get(),
                    name: name.clone(),
                    status: status.as_ref().to_owned(),
                })
                .await;
            let manager = self.clone();
            tokio::spawn(async move {
                if let Err(error) = manager.wake_session_deliveries(parent).await {
                    tracing::debug!(session_id = parent, %error, "deferred subagent completion wakeup");
                }
            });
        }
        Ok(())
    }
    async fn fail_agent_preparation(
        &self,
        pending: PreparingAgent,
        failure: agena_failure::Failure,
    ) -> Result<(), AppError> {
        let configuration = self
            .kernel()
            .reader
            .configuration(pending.child)
            .await
            .map_err(kernel_error)?;
        let mut agent = configuration
            .agent
            .clone()
            .ok_or_else(|| AppError::Internal("agent preparation has no identity".into()))?;
        agent.status = AgentStatus::Failed;
        agent.finished_at_ms = Some(Utc::now().timestamp_millis().max(pending.started));
        agent.failure = Some(failure.clone());
        if let Some(activity) = pending.activity {
            let command = RequestId::new();
            persist(|| {
                activity.end(
                    command,
                    BackgroundActivityOutcome::Failed {
                        diagnostic: bounded_diagnostic(failure.user.fallback.clone()),
                    },
                )
            })
            .await
            .map_err(kernel_error)?;
        }
        {
            let payload = bounded_agent_payload(
                serde_json::json!({"kind":"agent_result","message_id":pending.origin.map(EntryId::get),"name":pending.name,"agent_id":pending.child.get(),"status":AgentStatus::Failed,"text":format!("Agent launch failed: {}",failure.user.fallback),"failure":failure}),
            )?;
            let command = request_key(
                "agent-launch-delivery",
                &format!("{}:{}", pending.child.get(), pending.started),
            );
            persist(|| {
                self.kernel().sessions.finish_agent(
                    command,
                    pending.child,
                    agent.clone(),
                    format!("agent-launch:{}:{}", pending.child.get(), pending.started),
                    payload.clone(),
                )
            })
            .await
            .map_err(kernel_error)?;
        }
        if let Some(parent) = self
            .kernel()
            .reader
            .configuration(pending.child)
            .await
            .map_err(kernel_error)?
            .parent_session_id
        {
            self.state_for_session(parent)
                .await?
                .executor
                .plugin_manager()
                .broadcast_subagent_stop(agena_plugin_host::SubagentStopInput {
                    session_id: parent.get(),
                    child_session_id: pending.child.get(),
                    name: pending.name,
                    status: "failed".into(),
                })
                .await;
            let manager = self.clone();
            let parent_id = parent.get();
            tokio::spawn(async move {
                if let Err(error) = manager.wake_session_deliveries(parent_id).await {
                    tracing::debug!(session_id = parent_id, %error, "deferred failed subagent wakeup");
                }
            });
        }
        Ok(())
    }
}

fn bounded_diagnostic(mut text: String) -> String {
    truncate(&mut text, 4096);
    text
}

/// Both the activity outcome and the reliable delivery must fit 64 KiB after
/// JSON escaping. Full output and failure remain available on the child.
fn bounded_agent_payload(mut value: serde_json::Value) -> Result<serde_json::Value, AppError> {
    while serde_json::to_vec(&value)?.len() > 60 * 1024 {
        if let Some(text) = value
            .get("text")
            .and_then(serde_json::Value::as_str)
            .map(str::to_owned)
            .filter(|text| !text.is_empty())
        {
            let mut preview = text;
            let limit = preview.len() / 2;
            truncate(&mut preview, limit);
            value["text"] = preview.into();
            value["text_truncated"] = true.into();
        } else if !value["failure"].is_null() {
            let summary = value["failure"]["user"]["fallback"]
                .as_str()
                .map(str::to_owned)
                .map(bounded_diagnostic);
            value["failure"] = serde_json::Value::Null;
            value["failure_summary"] = summary.into();
            value["failure_truncated"] = true.into();
        } else {
            return Err(AppError::Config(
                "agent delivery envelope exceeds its byte budget".into(),
            ));
        }
    }
    Ok(value)
}

fn agent_tool_names(name: &str) -> [String; 3] {
    [
        format!("agent.{name}"),
        format!("agena.agent.{name}"),
        format!("agena_agent_{name}"),
    ]
}

fn resolve_subagent_profile_name(
    config: &RuntimeSessionManagerConfig,
    requested: Option<&str>,
) -> Result<String, AppError> {
    let name = match requested.map(str::trim) {
        Some("") => agena_runtime_config::DEFAULT_SUBAGENT_PROFILE,
        Some(name) => name,
        None => config
            .default_subagent_profile
            .as_deref()
            .filter(|name| !name.is_empty())
            .unwrap_or(agena_runtime_config::DEFAULT_SUBAGENT_PROFILE),
    };
    if let Err(reason) =
        config.validate_session_profile(Some(name), agena_domain::SessionRelationKind::Subagent)
    {
        let available = config
            .visible_subagent_profiles()
            .map(|(name, _)| name)
            .collect::<Vec<_>>()
            .join(", ");
        return Err(AppError::Config(format!(
            "{reason}. Available subagent profiles: {available}"
        )));
    }
    Ok(name.to_owned())
}
