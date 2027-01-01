//! An installed ACP agent drives inference. Its MCP tool calls are ordinary
//! session tool effects, owned by the current kernel attempt.
use super::*;
use crate::session::kernel::{KernelProviderState, input::read_text};
use agena_domain::{
    ActivityPayload, ExternalAgent, MessageAuthor, MessageOrigin, ResourceDelivery, ResourceKind,
    ResourceReference, UserInputOption, UserInputQuestion,
};
use agena_storage::kernel::{ExternalAgentPendingTurn, ExternalAgentPromptDelivery};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub(super) mod acp;
pub(super) mod auth;
pub(super) mod cancellation;
mod client_tools;
pub(super) mod control_plane;
mod elicitation;
pub(super) mod idle;
pub(super) mod input_requests;
mod lifecycle;
mod mcp;
mod options;
mod prompt;
mod quota;
mod state;
pub(super) mod steering;
mod transcript;

pub(super) use elicitation::FORM_INPUT_KIND;

pub(super) fn require_direct_user(
    author: Option<&MessageAuthor>,
    origin: Option<&MessageOrigin>,
) -> Result<(), AppError> {
    if author.is_some_and(MessageAuthor::is_instance_operator)
        && origin.is_some_and(|origin| origin.platform.is_local())
    {
        Ok(())
    } else {
        Err(AppError::Config(
            "External agent sessions accept direct user messages.".into(),
        ))
    }
}

pub(super) fn require_external_agent_turn_allowed(
    configuration: &agena_storage::kernel::SessionConfiguration,
    author: Option<&MessageAuthor>,
    origin: Option<&MessageOrigin>,
) -> Result<(), AppError> {
    if is_mirrored_acp_subagent(configuration) {
        return Err(mirrored_subagent_read_only_error());
    }
    if configuration.relation_kind == agena_domain::SessionRelationKind::Subagent
        || configuration.owner.is_some()
        || configuration.channel_authority.is_some()
    {
        return Ok(());
    }
    require_direct_user(author, origin)
}

pub(super) fn is_mirrored_acp_subagent(
    configuration: &agena_storage::kernel::SessionConfiguration,
) -> bool {
    configuration.external_agent_mirrored
}

pub(super) fn mirrored_subagent_read_only_error() -> AppError {
    AppError::Config(
        "This session is a read-only ACP subagent mirror managed by its parent session. Continue the conversation in the parent session instead."
            .into(),
    )
}

pub(super) fn validate_document(document: &ComposerDocument) -> Result<(), AppError> {
    let supported = document.0.iter().all(|node| match node {
        ComposerNode::Text { .. } => true,
        ComposerNode::Activity { activity } => match &activity.payload {
            ActivityPayload::SkillReference(_) | ActivityPayload::TextArtifact(_) => true,
            ActivityPayload::Resource(resource) => match resource.delivery {
                ResourceDelivery::Reference => matches!(
                    resource.reference,
                    ResourceReference::WorkspacePath { .. } | ResourceReference::Url { .. }
                ),
                ResourceDelivery::ModelInput => {
                    !matches!(resource.kind, ResourceKind::Directory | ResourceKind::Url)
                }
            },
            _ => false,
        },
    });
    if !supported {
        return Err(AppError::Config(
            "External agent sessions accept text, attachments, and references to project files or skills.".into(),
        ));
    }
    Ok(())
}

impl SessionManager {
    pub(super) fn list_external_agents(&self) -> Vec<agena_domain::ExternalAgentCatalogEntry> {
        self.global_state
            .load_full()
            .config
            .acp
            .resolve_catalog()
            .into_iter()
            .map(|resolved| {
                let available = acp::is_agent_available(&resolved);
                let mut entry = resolved.catalog_entry();
                entry.available = Some(available);
                entry
            })
            .collect()
    }

    pub(super) fn resolve_external_agent(
        &self,
        agent: &ExternalAgent,
    ) -> Result<agena_domain::ResolvedExternalAgent, AppError> {
        self.global_state
            .load_full()
            .config
            .acp
            .resolve(agent)
            .ok_or_else(|| {
                AppError::Config(format!(
                    "External agent `{}` is not configured or is disabled. Configure it under acp.agents in global settings.",
                    agent.id()
                ))
            })
    }

    pub(super) async fn session_external_agent_cwd(
        &self,
        executor: &ToolExecutor,
    ) -> Result<std::path::PathBuf, AppError> {
        let root = executor.workspace_root();
        if root.as_os_str().is_empty() || !root.exists() {
            self.default_external_agent_cwd().await
        } else {
            lifecycle::canonical_directory(root).await
        }
    }

    pub(super) async fn external_agent(
        &self,
        session: SessionId,
    ) -> Result<Option<ExternalAgent>, AppError> {
        let configuration = read_with_busy_retry(session, "external_agent", || {
            self.kernel().reader.configuration(session)
        })
        .await?;
        if let Some(agent) = configuration.external_agent.clone() {
            return Ok(Some(agent));
        }
        if configuration.owner.is_some() && configuration.profile.is_none() {
            let state = self.state_for_session(session).await?;
            let profile = self.conversation_profile(&configuration, &state).await?;
            if let agena_domain::AgentRuntimeConfig::Acp { agent, options, .. } =
                profile.definition.runtime
            {
                let change = SessionConfigurationChange {
                    external_agent: Some(agent.clone()),
                    external_agent_selection: (!options.is_empty()).then(|| {
                        agena_storage::kernel::ExternalAgentSelectionChange {
                            expected: configuration.external_agent_selection.clone(),
                            selection: options,
                        }
                    }),
                    ..Default::default()
                };
                if self
                    .kernel()
                    .sessions
                    .configure(RequestId::new(), session, change)
                    .await
                    .is_ok()
                {
                    return Ok(Some(agent));
                }
            }
        }
        Ok(None)
    }

    pub(super) async fn external_agent_prompt_preview(
        &self,
        session: SessionId,
        agent: ExternalAgent,
    ) -> Result<agena_prompt_layers::PromptResolution, AppError> {
        use agena_prompt_layers::{
            FragmentId, PromptResolution, PromptScope, PromptWarning, PromptWarningKind,
        };

        let _permit = self.reserve_execution()?;
        let state = self.state_for_session(session).await?;
        let context = self.execution_context_with_state(session, &state).await?;
        let executor = state.executor.for_session_context_async(&context).await;
        let cwd = self.session_external_agent_cwd(&executor).await?;
        let spec = self.resolve_external_agent(&agent)?;
        let supports_prompt =
            if let Some(caps) = self.external_control_plane.cached_capabilities(&spec) {
                Ok(caps)
            } else {
                self.prepare_exclusive_external_agent_spawn(&spec).await;
                let mut client = self.spawn_external_agent(spec.clone(), &cwd)?;
                let caps = client
                    .lifecycle_capabilities(&self.shutdown.child_token())
                    .await;
                self.record_external_agent_memo(&spec, &client);
                self.retire_external_agent_client(client).await;
                caps
            };
        if !supports_prompt?.system_prompt {
            return Ok(PromptResolution::from_fragments(
                Vec::new(),
                vec![PromptWarning {
                    id: FragmentId::parse("agena.runtime.acp-system-prompt")
                        .expect("valid ACP fragment id"),
                    scope: PromptScope::Runtime,
                    kind: PromptWarningKind::ConditionNotMatched,
                    detail: format!(
                        "{} does not advertise appended system instructions over ACP.",
                        spec.name
                    ),
                }],
            ));
        }
        Ok(self
            .external_agent_system_prompt(&executor, &state, &context, &agent, session, None)
            .await)
    }

    pub(super) async fn default_external_agent_cwd(&self) -> Result<std::path::PathBuf, AppError> {
        let candidate = self
            .global_state
            .load_full()
            .executor
            .workspace_root()
            .to_path_buf();
        if !candidate.as_os_str().is_empty() && candidate.is_dir() {
            return lifecycle::canonical_directory(&candidate).await;
        }
        let fallback = std::env::current_dir().unwrap_or_else(|_| std::env::temp_dir());
        lifecycle::canonical_directory(&fallback).await
    }

    pub(super) async fn inspect_external_agent_providers(
        &self,
        id: i64,
    ) -> Result<agena_domain::ExternalAgentProviders, AppError> {
        let session = session_id(id)?;
        self.require_writable_bot_history(id).await?;
        let agent = self
            .external_agent(session)
            .await?
            .ok_or_else(|| AppError::Config("This session has no external agent.".into()))?;
        let _permit = self.reserve_execution()?;
        let state = self.state_for_session(session).await?;
        let context = self
            .execution_context_for_execution(session, &state, None)
            .await?;
        let executor = state.executor.for_session_context_async(&context).await;
        let cwd = lifecycle::canonical_directory(executor.workspace_root()).await?;
        self.inspect_external_agent_providers_in_cwd(&agent, &cwd)
            .await
    }

    pub(in crate::session::manager) async fn inspect_external_agent_providers_by_agent(
        &self,
        agent: ExternalAgent,
    ) -> Result<agena_domain::ExternalAgentProviders, AppError> {
        let _permit = self.reserve_execution()?;
        let cwd = self.default_external_agent_cwd().await?;
        self.inspect_external_agent_providers_in_cwd(&agent, &cwd)
            .await
    }

    pub(in crate::session::manager) async fn inspect_external_agent_quota_by_agent(
        &self,
        agent: ExternalAgent,
        refresh: bool,
    ) -> Result<agena_domain::ExternalAgentQuota, AppError> {
        let _permit = self.reserve_execution()?;
        let spec = self.resolve_external_agent(&agent)?;
        let cancel = self.shutdown.child_token();
        quota::inspect_quota(&spec, refresh, &cancel).await
    }

    async fn inspect_external_agent_providers_in_cwd(
        &self,
        agent: &ExternalAgent,
        cwd: &std::path::Path,
    ) -> Result<agena_domain::ExternalAgentProviders, AppError> {
        let spec = self.resolve_external_agent(agent)?;
        let cancel = self.shutdown.child_token();
        if control_plane::supports_concurrent_control_plane(&spec) {
            return self
                .external_control_plane
                .inspect_providers(&spec, cwd, &self.control_tasks, &self.shutdown, &cancel)
                .await;
        }
        self.prepare_exclusive_external_agent_spawn(&spec).await;
        let mut client = self.spawn_external_agent(spec.clone(), cwd)?;
        let result = client.provider_catalog(&cancel).await;
        self.record_external_agent_memo(&spec, &client);
        self.retire_external_agent_client(client).await;
        result
    }

    pub(super) async fn run_external_agent(
        &self,
        agent: ExternalAgent,
        attempt: &AttemptHandle,
        execution: &ExecutionView,
        control: Arc<RunControl>,
        state: Arc<ExecutionState>,
        system: Option<&str>,
    ) -> Result<(), AppError> {
        control.phase(agena_domain::ExecutionPhase::PreparingModel);
        let context = self
            .execution_context_for_execution(control.session, &state, Some(control.execution))
            .await?;
        let executor = state
            .executor
            .for_session_context_async(&context)
            .await
            .with_cancellation_token(Some(control.cancel.clone()));
        let cwd = self.session_external_agent_cwd(&executor).await?;
        let configuration = read_with_busy_retry(control.session, "external_agent_context", || {
            self.kernel().reader.configuration(control.session)
        })
        .await?;
        if is_mirrored_acp_subagent(&configuration) {
            return Err(mirrored_subagent_read_only_error());
        }
        let directories = lifecycle::directories_for_agent(
            &executor,
            &cwd,
            &configuration.external_agent_directories,
        )
        .await?;
        let mut session_context = acp::SessionContext {
            system_prompt: self
                .external_agent_system_prompt(
                    &executor,
                    &state,
                    &context,
                    &agent,
                    control.session,
                    system,
                )
                .await
                .text,
            additional_directories: directories,
            ..Default::default()
        };

        let command = RequestId::new();
        let opened = persist(|| attempt.begin_external_agent_round(command))
            .await
            .map_err(kernel_error)?
            .value;
        session_context
            .selected_options
            .clone_from(&opened.selection);
        let round = opened.round;
        let facts =
            read_with_busy_retry(control.session, "external_agent_prompt", || round.prompt())
                .await?;
        let continuity_can_resume_previous = opened
            .continuity
            .as_ref()
            .map(|c| c.can_resume_previous);
        let continuity_can_resume_pending = opened
            .continuity
            .as_ref()
            .map(|c| c.can_resume_pending);
        let input = prompt::TurnInput::new(&facts, execution, &configuration, opened.continuity)?;
        let retry = opened
            .pending
            .as_ref()
            .filter(|prior| prior.message == execution.message_id);
        let delivery = retry.map_or(ExternalAgentPromptDelivery::Unsent, |prior| prior.delivery);
        let keyed_retry = match delivery {
            ExternalAgentPromptDelivery::Accepted => {
                return Err(AppError::ExternalAgentPromptAlreadyAccepted);
            }
            ExternalAgentPromptDelivery::Unconfirmed => {
                return Err(AppError::ExternalAgentPromptUncertain);
            }
            ExternalAgentPromptDelivery::Keyed { prompt } => Some(prompt),
            ExternalAgentPromptDelivery::Unsent => None,
        };
        let had_previous_agena_turn = opened.previous.is_some();
        let previous = opened
            .previous
            .filter(|prior| prior.cwd == cwd && input.can_resume(prior));
        let native_resume = previous
            .as_ref()
            .map(|prior| prior.native_id.as_str())
            .or_else(|| {
                opened
                    .link
                    .as_ref()
                    .filter(|link| {
                        link.cwd == cwd
                            && (opened
                                .pending
                                .as_ref()
                                .is_some_and(|pending| input.can_resume_pending(pending))
                                || link
                                    .resume_at
                                    .as_ref()
                                    .is_some_and(|anchor| input.can_resume_anchor(anchor)))
                    })
                    .map(|link| link.native_id.as_str())
            });
        if keyed_retry.is_some() && native_resume.is_none() {
            self.close_idle_external_agent(control.session).await;
            return Err(AppError::ExternalAgentPromptUncertain);
        }
        let is_stale_empty_prelink = !had_previous_agena_turn
            && opened.pending.is_none()
            && opened.link.as_ref().is_some_and(|link| {
                link.incarnation.is_none()
                    && matches!(
                        link.resume_at,
                        Some(ExternalAgentHistoryAnchor { tail: None })
                    )
            });
        if self.is_acp_scope()
            && opened.link.is_some()
            && native_resume.is_none()
            && !is_stale_empty_prelink
        {
            tracing::warn!(
                session_id = control.session.get(),
                cwd = %cwd.display(),
                link_cwd = ?opened.link.as_ref().map(|link| &link.cwd),
                has_previous = had_previous_agena_turn,
                has_pending = opened.pending.is_some(),
                has_resume_at = opened.link.as_ref().is_some_and(|link| link.resume_at.is_some()),
                continuity_can_resume_previous,
                continuity_can_resume_pending,
                "refusing ACP turn because linked native conversation cannot be resumed"
            );
            self.close_idle_external_agent(control.session).await;
            return Err(AppError::ExternalAgentResumeUnavailable);
        }
        let mut spec = self.resolve_external_agent(&agent)?;
        if let Ok(profile) = self.conversation_profile(&configuration, &state).await
            && profile.definition.runtime.acp_client_tools() == Some(false)
        {
            spec.client_tools = false;
        }
        let mut reclaimed = false;
        let mut client = if control_plane::supports_concurrent_control_plane(&spec)
            && let Some(warm) = self
                .take_idle_external_agent(
                    control.session,
                    &spec,
                    &cwd,
                    &session_context.additional_directories,
                )
                .await
        {
            reclaimed = true;
            warm.client
        } else {
            self.close_idle_external_agent(control.session).await;
            self.prepare_exclusive_external_agent_spawn(&spec).await;
            self.spawn_external_agent_with_directories(
                spec.clone(),
                &cwd,
                &session_context.additional_directories,
            )?
        };
        client.track_auth_status(auth::LiveStatus::register(self, control.session));
        let mut capabilities = match client.prompt_capabilities(&control.cancel).await {
            Ok(caps) => caps,
            Err(error) if reclaimed && !matches!(error, AppError::Cancelled) => {
                tracing::debug!(
                    agent = agent.id(),
                    %error,
                    "reclaimed idle ACP peer failed preflight; respawning fresh connection"
                );
                client.close().await;
                reclaimed = false;
                self.prepare_exclusive_external_agent_spawn(&spec).await;
                client = self.spawn_external_agent_with_directories(
                    spec.clone(),
                    &cwd,
                    &session_context.additional_directories,
                )?;
                client.track_auth_status(auth::LiveStatus::register(self, control.session));
                client.prompt_capabilities(&control.cancel).await?
            }
            Err(error) => {
                client.close().await;
                return Err(error);
            }
        };
        self.record_external_agent_memo(&spec, &client);
        if keyed_retry.is_some() && !client.uses_v2() {
            client.close().await;
            return Err(AppError::ExternalAgentPromptUncertain);
        }
        let (mut blocks, media_leases) = input
            .blocks_with_capabilities(
                &self.kernel().reader,
                control.session,
                &agent.run_identity(),
                agent.clone(),
                &cwd,
                capabilities,
            )
            .await?;
        let manual_compact = is_native_compact_turn(&blocks);
        if manual_compact
            && state
                .executor
                .plugin_manager()
                .has_subscription(agena_plugin_host::HookSubscription::COMPACTION_BEFORE)
        {
            if let Err(error) = state
                .executor
                .plugin_manager()
                .dispatch_compaction_before(agena_plugin_host::CompactionBeforeInput {
                    session_id: control.session.get(),
                    model: agent.run_identity().to_string(),
                    automatic: false,
                    estimated_tokens: None,
                })
                .await
            {
                let _ = self.flush_hook_runs(attempt, control.session, &state).await;
                client.close().await;
                return Err(AppError::Config(error.diagnostic_message().to_owned()));
            }
            self.flush_hook_runs(attempt, control.session, &state)
                .await?;
        }
        let preserve_native_cache_for_compact =
            !had_previous_agena_turn && native_resume.is_some() && manual_compact;
        if preserve_native_cache_for_compact {
            // Keep the native agent's original system prompt and tool schema
            // intact during pre-takeover `/compact` so compaction hits the warm
            // native prefix cache before Agena attaches its prompt and MCP tools.
            session_context.system_prompt.clear();
        }
        if native_resume.is_none()
            && input.has_prior_turns()
            && let Some(handoff) = input
                .prior_transcript_handoff(&self.kernel().reader, control.session, &facts.sources)
                .await?
        {
            if client
                .lifecycle_capabilities(&control.cancel)
                .await?
                .system_prompt
            {
                if !session_context.system_prompt.trim().is_empty() {
                    session_context.system_prompt.push_str("\n\n");
                }
                session_context.system_prompt.push_str(&handoff);
            } else {
                blocks.insert(0, serde_json::json!({ "type": "text", "text": handoff }));
            }
        }
        if !session_context.system_prompt.trim().is_empty()
            && !client
                .lifecycle_capabilities(&control.cancel)
                .await?
                .system_prompt
        {
            let notice = serde_json::to_string(&agena_runtime_contracts::NoticePart {
                kind: "external_agent_system_prompt_unavailable".into(),
                summary: format!(
                    "{} cannot accept Agena's additional system instructions in this session.",
                    spec.name
                ),
                detail: None,
                title: Some("Agena system instructions unavailable".into()),
            })?;
            let request = RequestId::new();
            persist(|| attempt.notice(request, notice.clone()))
                .await
                .map_err(kernel_error)?;
        }
        let has_images = blocks.iter().any(|block| block["type"] == "image");
        let turn = Arc::new(ExternalTurn {
            manager: self.clone(),
            control: control.clone(),
            attempt: attempt.clone(),
            executor,
            round: round.clone(),
            agent: agent.clone(),
            agena_mcp_injected: std::sync::atomic::AtomicBool::new(false),
            transcript: Default::default(),
            terminals: Default::default(),
            mcp_router: McpSubagentRouter::default(),
        });
        let mut bridge = if preserve_native_cache_for_compact {
            None
        } else {
            client.bridge(turn.clone()).await?
        };
        if bridge.is_some() {
            turn.agena_mcp_injected
                .store(true, std::sync::atomic::Ordering::Release);
        }
        let fresh_open_purpose = if keyed_retry.is_some() {
            acp::OpenPurpose::RetryPrompt
        } else {
            acp::OpenPurpose::Prompt
        };
        let initial_open_purpose = if reclaimed && native_resume.is_some() && keyed_retry.is_none()
        {
            acp::OpenPurpose::ResumeOnly
        } else {
            fresh_open_purpose
        };
        let mut native = None;
        let mut created_new_native = false;
        let mut client = Some(client);
        let outcome = async {
            let mut session = match client
                .as_mut()
                .expect("ACP turn client present")
                .start_with_context(
                    &cwd,
                    bridge.as_ref().map(mcp::Bridge::descriptor),
                    native_resume.map(|id| (id, &opened.state)),
                    has_images,
                    initial_open_purpose,
                    &session_context,
                    &control.cancel,
                )
                .await
            {
                Ok(session) => session,
                Err(error)
                    if reclaimed
                        && !matches!(
                            error,
                            AppError::Cancelled
                                | AppError::ProviderClassified {
                                    kind: agena_provider::ProviderErrorKind::Authentication,
                                    ..
                                }
                        ) =>
                {
                    tracing::debug!(
                        agent = agent.id(),
                        %error,
                        "reclaimed idle ACP peer could not resume; retrying on a fresh connection"
                    );
                    if let Some(old_bridge) = bridge.take() {
                        old_bridge.close().await;
                    }
                    if let Some(old_client) = client.take() {
                        old_client.close().await;
                    }
                    reclaimed = false;
                    self.prepare_exclusive_external_agent_spawn(&spec).await;
                    let mut fresh = self.spawn_external_agent_with_directories(
                        spec.clone(),
                        &cwd,
                        &session_context.additional_directories,
                    )?;
                    fresh.track_auth_status(auth::LiveStatus::register(self, control.session));
                    capabilities = fresh.prompt_capabilities(&control.cancel).await?;
                    self.record_external_agent_memo(&spec, &fresh);
                    bridge = if preserve_native_cache_for_compact {
                        None
                    } else {
                        fresh.bridge(turn.clone()).await?
                    };
                    turn.agena_mcp_injected
                        .store(bridge.is_some(), std::sync::atomic::Ordering::Release);
                    let opened_session = fresh
                        .start_with_context(
                            &cwd,
                            bridge.as_ref().map(mcp::Bridge::descriptor),
                            native_resume.map(|id| (id, &opened.state)),
                            has_images,
                            fresh_open_purpose,
                            &session_context,
                            &control.cancel,
                        )
                        .await;
                    client = Some(fresh);
                    opened_session?
                }
                Err(error) => return Err(error),
            };
            let _ = reclaimed;
            let client_ref = client.as_mut().expect("ACP turn client present");
            created_new_native = !session.resumed;
            let incarnation = opened
                .link
                .as_ref()
                .filter(|link| session.resumed && link.native_id == session.id)
                .and_then(|link| link.incarnation)
                .unwrap_or_else(|| round.id());
            let link = native.insert(ExternalAgentLink {
                native_id: session.id.clone(),
                cwd: cwd.clone(),
                incarnation: Some(incarnation),
                resume_at: None,
            });
            let command = RequestId::new();
            let pending = input.pending_turn(round.id(), delivery)?;
            persist(|| round.bind_external_agent_link(command, link.clone(), pending.clone()))
                .await
                .map_err(kernel_error)?;
            if self.is_acp_scope() {
                self.sync_persisted_acp_session_permissions_preserving_existing(control.session)
                    .await;
            }
            for (kind, value) in &opened.selection {
                client_ref
                    .set_option(&mut session, kind, value, &control.cancel)
                    .await?;
            }
            let invoked_command = invoked_external_agent_command(&blocks).or_else(|| {
                blocks
                    .first()
                    .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
                    .and_then(|block| block.get("text").and_then(Value::as_str))
                    .and_then(|text| prompt::bare_slash_command_name(text, &session.state.commands))
                    .map(str::to_owned)
            });
            let routed_command =
                prompt::route_command(&mut blocks, &session.state.commands, capabilities)?;
            let routed_command_name = routed_command.then_some(invoked_command).flatten();
            let delivery = if client_ref.uses_v2() && !routed_command {
                let prompt = Sha256::digest(serde_json::to_vec(&blocks)?).into();
                if keyed_retry.is_some_and(|previous| prompt != previous) {
                    return Err(AppError::ExternalAgentPromptUncertain);
                }
                ExternalAgentPromptDelivery::Keyed { prompt }
            } else {
                ExternalAgentPromptDelivery::Unconfirmed
            };
            let replayed_users = session.replacements.take_replayed_users();
            let activity = session.activity;
            session.state.options = session.options.clone();
            {
                let mut transcript = turn.transcript.lock().await;
                transcript
                    .start_native_session(
                        &turn,
                        link.clone(),
                        &opened.state,
                        session.state,
                        session.replacements.into_updates(),
                    )
                    .await?;
                transcript.begin_turn_command(routed_command_name);
            }
            // ACP owns the conversation history. A new native session receives
            // the current user's composer document.
            if !session.resumed && (input.has_prior_turns() || session.missing_previous) {
                let summary = if session.missing_previous {
                    format!(
                        "{} no longer has the linked conversation and opened a new one.",
                        spec.name
                    )
                } else {
                    format!(
                        "{} opened a new conversation with fresh context.",
                        spec.name
                    )
                };
                let notice = serde_json::to_string(&agena_runtime_contracts::NoticePart {
                    kind: "external_agent_context_reset".into(),
                    summary,
                    detail: None,
                    title: Some("External agent context".into()),
                })?;
                let command = RequestId::new();
                persist(|| attempt.notice(command, notice.clone()))
                    .await
                    .map_err(kernel_error)?;
            }
            control.phase(agena_domain::ExecutionPhase::StreamingModel);
            turn.record_prompt_delivery(delivery).await?;
            let mut prompt_outcome = client_ref
                .prompt(&link.native_id, blocks, activity, replayed_users, &turn)
                .await;
            let mut accumulated_usage: Option<agena_provider::CompletionUsage> = None;
            let mut stop_hook_count = 0usize;
            let mut stop_hook_active = false;
            let mut followup_index = 0usize;
            loop {
                match prompt_outcome {
                    Ok(mut completed) => {
                        if let Some(usage) = completed.usage.as_ref() {
                            match accumulated_usage.as_mut() {
                                Some(total) => total.add_assign(usage),
                                None => accumulated_usage = Some(usage.clone()),
                            }
                        }
                        if manual_compact || control.cancel.is_cancelled() {
                            completed.usage = accumulated_usage;
                            break Ok(completed);
                        }
                        let continuation = self
                            .stop_hook_followup_message(
                                attempt,
                                &control,
                                &state,
                                &mut stop_hook_count,
                                &mut stop_hook_active,
                                None,
                            )
                            .await?;
                        let Some(continuation) = continuation else {
                            completed.usage = accumulated_usage;
                            break Ok(completed);
                        };
                        followup_index += 1;
                        control.phase(agena_domain::ExecutionPhase::StreamingModel);
                        let followup_blocks = vec![json!({"type": "text", "text": continuation})];
                        prompt_outcome = client_ref
                            .prompt_followup(
                                &link.native_id,
                                followup_blocks,
                                followup_index,
                                &turn,
                            )
                            .await;
                    }
                    Err(error) => {
                        if !control.cancel.is_cancelled() && !matches!(error, AppError::Cancelled) {
                            let _ = self
                                .stop_hook_followup_message(
                                    attempt,
                                    &control,
                                    &state,
                                    &mut stop_hook_count,
                                    &mut stop_hook_active,
                                    Some(error.to_string()),
                                )
                                .await;
                        }
                        break Err(error);
                    }
                }
            }
        }
        .await;
        drop(media_leases);
        turn.close_native_terminals().await;
        // Revoke the tools grant before releasing the attempt.
        if let Some(bridge) = bridge {
            bridge.close().await;
        }
        let completed = match outcome {
            Ok(completed) if !control.cancel.is_cancelled() => completed,
            outcome => {
                let cancelled =
                    control.cancel.is_cancelled() || matches!(outcome, Err(AppError::Cancelled));
                if let Some(client) = client {
                    client.close().await;
                }
                return if cancelled {
                    Err(AppError::Cancelled)
                } else {
                    outcome.map(|_| ())
                };
            }
        };
        let finish_reason = match completed.stop_reason.as_deref() {
            Some("end_turn") => agena_domain::FinishReason::Stop,
            Some("refusal") => agena_domain::FinishReason::ContentFilter,
            Some("max_tokens") => agena_domain::FinishReason::MaxTokens,
            Some("max_turn_requests") => {
                let notice = serde_json::to_string(&agena_runtime_contracts::NoticePart {
                    kind: "external_agent_turn_limit".into(),
                    summary: format!("{} reached its request limit for this turn.", spec.name),
                    detail: None,
                    title: None,
                })?;
                let command = RequestId::new();
                persist(|| attempt.notice(command, notice.clone()))
                    .await
                    .map_err(kernel_error)?;
                agena_domain::FinishReason::Other
            }
            _ => agena_domain::FinishReason::Other,
        };
        let link = native.ok_or_else(|| AppError::Internal("missing native session".into()))?;
        let replay = if let Some(cursor) = completed.fork_cursor {
            serde_json::to_value(ExternalAgentForkCursor {
                native_id: link.native_id.clone(),
                incarnation: link.incarnation,
                message_id: execution.message_id,
                native_message_id: cursor.message_id,
                cursor_id: cursor.cursor_id,
                fork: cursor.fork,
                rewind: cursor.rewind,
            })?
        } else {
            Value::Null
        };
        let mut provider = KernelProviderState::new(agent.run_identity(), replay);
        provider.finish_reason = Some(finish_reason);
        provider.usage = completed.usage;
        let provider = serde_json::to_value(provider)?;
        let command = RequestId::new();
        persist(|| round.finish(command, Some(provider.clone()), true))
            .await
            .map_err(kernel_error)?;

        // Finish the exact attempt after draining its targeted deliveries.
        // Untargeted background completions stay pending so they are never
        // appended below a finished reply and can wake the session cleanly.
        let resume = input.resume_state(control.session, round.id(), link)?;
        loop {
            self.consume_targeted_deliveries(
                control.session,
                control.execution,
                execution.message_id,
            )
            .await?;
            let command = RequestId::new();
            persist(|| attempt.prepare_stop(command, StopConditions::default()))
                .await
                .map_err(kernel_error)?;
            let command = RequestId::new();
            match persist(|| attempt.finish_external_agent(command, resume.clone())).await {
                Ok(receipt) if receipt.value.phase == ExecutionPhase::Succeeded => break,
                Ok(_) => return Err(AppError::Cancelled),
                Err(KernelError::PendingDelivery(execution)) if execution == control.execution => {
                    continue;
                }
                Err(error) => return Err(kernel_error(error)),
            }
        }
        let state = turn.transcript.lock().await.snapshot_state();
        self.invalidate_external_agent_control_plane(&agent, created_new_native)
            .await;
        if let Some(client) = client {
            if preserve_native_cache_for_compact {
                // Retire the bare native peer so the next real user turn opens
                // cleanly with Agena's full system prompt and MCP bridge.
                self.retire_external_agent_client(client).await;
            } else {
                self.park_external_agent(
                    client,
                    &spec,
                    &cwd,
                    &session_context.additional_directories,
                    resume,
                    state,
                )
                .await;
            }
        }
        Ok(())
    }
}

struct ExternalTurn {
    manager: SessionManager,
    control: Arc<RunControl>,
    attempt: AttemptHandle,
    executor: ToolExecutor,
    round: RoundHandle,
    agent: ExternalAgent,
    agena_mcp_injected: std::sync::atomic::AtomicBool,
    transcript: tokio::sync::Mutex<transcript::Transcript>,
    terminals: client_tools::Terminals,
    mcp_router: McpSubagentRouter,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct NormalizedMcpHint {
    mcp_function: String,
    target_tool: Option<String>,
}

#[derive(Debug, Clone, Default)]
struct RootMcpCall {
    mcp_function: Option<String>,
    target_tool: Option<String>,
}

#[derive(Debug, Default)]
struct TrackedAntigravityChild {
    alive: bool,
    last_activity_seq: u64,
    last_seen_seq: u64,
    available_hints: std::collections::VecDeque<NormalizedMcpHint>,
}

#[derive(Debug, Default)]
struct McpRouterState {
    root_mcp_calls: std::collections::HashMap<String, RootMcpCall>,
    children: std::collections::BTreeMap<String, TrackedAntigravityChild>,
}

struct McpSubagentRouter {
    state: StdMutex<McpRouterState>,
    state_notify: tokio::sync::Notify,
    refresh_notify: Arc<tokio::sync::Notify>,
    refresh_hook: StdMutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Default for McpSubagentRouter {
    fn default() -> Self {
        Self {
            state: StdMutex::new(McpRouterState::default()),
            state_notify: tokio::sync::Notify::new(),
            refresh_notify: Arc::new(tokio::sync::Notify::new()),
            refresh_hook: StdMutex::new(None),
        }
    }
}

impl McpSubagentRouter {
    fn note_root_mcp_tool_start(
        &self,
        call_id: &str,
        mcp_function: Option<&str>,
        target_tool: Option<&str>,
    ) {
        let entry = RootMcpCall {
            mcp_function: mcp_function
                .map(normalize_mcp_function_name)
                .filter(|value| !value.is_empty()),
            target_tool: target_tool
                .map(normalize_target_tool_name)
                .filter(|value| !value.is_empty()),
        };
        self.state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .root_mcp_calls
            .insert(call_id.to_owned(), entry);
        self.state_notify.notify_waiters();
    }

    fn note_root_mcp_tool_from_update(&self, call_id: &str, name: Option<&str>, update: &Value) {
        if is_terminal_acp_tool_status(update) {
            self.note_root_mcp_tool_finish(call_id);
            return;
        }
        let wrapped_name = extract_call_mcp_tool_agena_function(update);
        let resolved_name = wrapped_name.as_deref().or(name);
        let target_tool = extract_acp_mcp_target_tool(update);
        self.note_root_mcp_tool_start(call_id, resolved_name, target_tool.as_deref());
    }

    fn note_root_mcp_tool_finish(&self, call_id: &str) {
        let removed = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .root_mcp_calls
            .remove(call_id)
            .is_some();
        if removed {
            self.state_notify.notify_waiters();
        }
    }

    #[cfg(test)]
    fn has_root_mcp_in_flight(&self) -> bool {
        !self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .root_mcp_calls
            .is_empty()
    }

    fn update_antigravity_children(&self, children: Vec<acp::antigravity::ActiveAntigravityChild>) {
        {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if children.is_empty() {
                state.children.clear();
            } else {
                let mut seen = std::collections::HashSet::with_capacity(children.len());
                for child in children {
                    seen.insert(child.native_id.clone());
                    let tracked = state.children.entry(child.native_id).or_default();
                    tracked.alive = child.alive;
                    tracked.last_activity_seq = child.last_activity_seq;
                    if !child.alive {
                        tracked.available_hints.clear();
                        if let Some(max_seq) = child.recent_mcp_hints.iter().map(|h| h.seq).max() {
                            tracked.last_seen_seq = tracked.last_seen_seq.max(max_seq);
                        }
                    } else {
                        for hint in child.recent_mcp_hints {
                            if hint.seq <= tracked.last_seen_seq {
                                continue;
                            }
                            tracked.last_seen_seq = hint.seq;
                            let mcp_function = normalize_mcp_function_name(&hint.mcp_function);
                            if mcp_function.is_empty() {
                                continue;
                            }
                            let target_tool = hint
                                .target_tool
                                .as_deref()
                                .map(normalize_target_tool_name)
                                .filter(|value| !value.is_empty());
                            tracked.available_hints.push_back(NormalizedMcpHint {
                                mcp_function,
                                target_tool,
                            });
                        }
                    }
                }
                state.children.retain(|id, _| seen.contains(id));
            }
        }
        self.state_notify.notify_waiters();
    }

    fn refresh_notify(&self) -> Arc<tokio::sync::Notify> {
        self.refresh_notify.clone()
    }

    fn set_refresh_hook(&self, hook: Option<Arc<dyn Fn() + Send + Sync>>) {
        *self.refresh_hook.lock().unwrap_or_else(|e| e.into_inner()) = hook;
    }

    fn has_refresh_listener(&self) -> bool {
        Arc::strong_count(&self.refresh_notify) > 1
            || self
                .refresh_hook
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .is_some()
    }

    fn request_refresh(&self) {
        self.refresh_notify.notify_one();
        let hook = self
            .refresh_hook
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();
        if let Some(hook) = hook {
            hook();
        }
    }

    async fn resolve(
        &self,
        mcp_function: &str,
        target_tool: Option<&str>,
        grace_window: std::time::Duration,
    ) -> Option<String> {
        let req_fn = normalize_mcp_function_name(mcp_function);
        if req_fn.is_empty() {
            return None;
        }
        let req_tool = target_tool
            .map(normalize_target_tool_name)
            .filter(|value| !value.is_empty());
        let deadline = tokio::time::Instant::now() + grace_window;
        let mut refresh_requested = false;

        loop {
            // Register and enable the notification waiter BEFORE inspecting
            // router state so concurrent root/child updates cannot lose wakeups.
            let notified = self.state_notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();

            let has_refresh = self.has_refresh_listener();
            let should_wait = {
                let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let root_matches =
                    root_matches_request(&state.root_mcp_calls, &req_fn, req_tool.as_deref());
                if root_matches {
                    return None;
                }
                let has_alive = state.children.values().any(|child| child.alive);
                if !has_alive && !has_refresh {
                    return None;
                }
                if has_alive
                    && let Some(matched) =
                        try_consume_strong_match(&mut state.children, &req_fn, req_tool.as_deref())
                {
                    return Some(matched);
                }
                if tokio::time::Instant::now() >= deadline {
                    if has_alive
                        && state.root_mcp_calls.is_empty()
                        && let Some(matched) = try_consume_unique_weak_match(
                            &mut state.children,
                            &req_fn,
                            req_tool.as_deref(),
                        )
                    {
                        return Some(matched);
                    }
                    return None;
                }
                true
            };

            if !should_wait {
                return None;
            }
            if !refresh_requested {
                refresh_requested = true;
                self.request_refresh();
            }
            let _ = tokio::time::timeout_at(deadline, notified).await;
        }
    }
}

pub(super) fn acp_tool_status_phase(status: Option<&str>) -> Option<ToolPhase> {
    match status?.trim().to_ascii_lowercase().as_str() {
        "completed" | "succeeded" | "success" => Some(ToolPhase::Succeeded),
        "failed" | "error" => Some(ToolPhase::Failed),
        "cancelled" | "canceled" => Some(ToolPhase::Cancelled),
        _ => None,
    }
}

fn is_terminal_acp_tool_status(update: &Value) -> bool {
    acp_tool_status_phase(update["status"].as_str()).is_some()
}

fn decode_json_object_value(
    value: &Value,
) -> Option<std::borrow::Cow<'_, serde_json::Map<String, Value>>> {
    if let Some(map) = value.as_object() {
        return Some(std::borrow::Cow::Borrowed(map));
    }
    let text = value.as_str()?.trim();
    if !text.starts_with('{') {
        return None;
    }
    match serde_json::from_str::<Value>(text).ok()? {
        Value::Object(map) => Some(std::borrow::Cow::Owned(map)),
        _ => None,
    }
}

pub(super) fn extract_target_tool_from_args(args: &Value) -> Option<String> {
    let map = decode_json_object_value(args)?;
    if let Some(tool) = map
        .get("tool")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|tool| !tool.is_empty())
    {
        return Some(tool.to_owned());
    }
    for nested_key in ["Arguments", "arguments"] {
        if let Some(nested) = map.get(nested_key)
            && let Some(nested_map) = decode_json_object_value(nested)
            && let Some(tool) = nested_map
                .get("tool")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|tool| !tool.is_empty())
        {
            return Some(tool.to_owned());
        }
    }
    None
}

fn extract_acp_mcp_target_tool(update: &Value) -> Option<String> {
    for pointer in ["/rawInput", "/args", "/input"] {
        if let Some(args) = update.pointer(pointer)
            && let Some(tool) = extract_target_tool_from_args(args)
        {
            return Some(tool);
        }
    }
    None
}

fn strip_agena_mcp_prefix(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("mcp__")
        && let Some((server, tool)) = rest.split_once("__")
        && is_injected_agena_mcp_server_name(server)
    {
        return tool.trim();
    }
    if let Some(rest) = trimmed.strip_prefix("mcp_agena_") {
        if let Some((tag, tool)) = rest.split_once('_')
            && is_agena_mcp_disambiguation_tag(tag)
            && !tool.is_empty()
        {
            return tool.trim();
        }
        return rest.trim();
    }
    if let Some(rest) = trimmed.strip_prefix("mcp_agena-")
        && let Some((tag, tool)) = rest.split_once('_')
        && is_agena_mcp_disambiguation_tag(tag)
        && !tool.is_empty()
    {
        return tool.trim();
    }
    if let Some(rest) = trimmed.strip_prefix("agena.") {
        return rest.trim();
    }
    trimmed
}

fn normalize_mcp_function_name(raw: &str) -> String {
    let stripped = strip_agena_mcp_prefix(raw);
    stripped
        .strip_prefix("agena.")
        .unwrap_or(stripped)
        .trim()
        .to_ascii_lowercase()
}

fn normalize_target_tool_name(raw: &str) -> String {
    let stripped = strip_agena_mcp_prefix(raw);
    stripped
        .strip_prefix("agena.")
        .unwrap_or(stripped)
        .trim()
        .to_ascii_lowercase()
}

fn root_matches_request(
    root_calls: &std::collections::HashMap<String, RootMcpCall>,
    req_fn: &str,
    req_tool: Option<&str>,
) -> bool {
    root_calls.values().any(|call| {
        let Some(root_fn) = call.mcp_function.as_deref() else {
            return true;
        };
        if root_fn != req_fn {
            return false;
        }
        match (call.target_tool.as_deref(), req_tool) {
            (Some(root_tool), Some(req_tool)) => root_tool == req_tool,
            _ => true,
        }
    })
}

fn try_consume_strong_match(
    children: &mut std::collections::BTreeMap<String, TrackedAntigravityChild>,
    req_fn: &str,
    req_tool: Option<&str>,
) -> Option<String> {
    let winner = children
        .iter()
        .filter(|(_, child)| child.alive)
        .filter_map(|(native_id, child)| {
            let hint_index = child.available_hints.iter().position(|hint| {
                hint.mcp_function == req_fn
                    && match req_tool {
                        Some(req_tool) => hint.target_tool.as_deref() == Some(req_tool),
                        None => hint.target_tool.is_none(),
                    }
            })?;
            Some((native_id.clone(), child.last_activity_seq, hint_index))
        })
        .max_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));

    let (native_id, _, hint_index) = winner?;
    if let Some(child) = children.get_mut(&native_id) {
        child.available_hints.remove(hint_index);
    }
    Some(native_id)
}

fn try_consume_unique_weak_match(
    children: &mut std::collections::BTreeMap<String, TrackedAntigravityChild>,
    req_fn: &str,
    req_tool: Option<&str>,
) -> Option<String> {
    req_tool?;
    let mut matches =
        children
            .iter()
            .filter(|(_, child)| child.alive)
            .filter_map(|(native_id, child)| {
                let hint_index = child
                    .available_hints
                    .iter()
                    .position(|hint| hint.mcp_function == req_fn && hint.target_tool.is_none())?;
                Some((native_id.clone(), hint_index))
            });
    let (native_id, hint_index) = matches.next()?;
    if matches.next().is_some() {
        return None;
    }
    if let Some(child) = children.get_mut(&native_id) {
        child.available_hints.remove(hint_index);
    }
    Some(native_id)
}

impl ExternalTurn {
    async fn record_prompt_delivery(
        &self,
        delivery: ExternalAgentPromptDelivery,
    ) -> Result<(), AppError> {
        let command = RequestId::new();
        persist(|| {
            self.round
                .record_external_agent_prompt_delivery(command, delivery)
        })
        .await
        .map_err(kernel_error)
    }

    async fn update_native(
        &self,
        root: &str,
        source: &str,
        update: &Value,
    ) -> Result<(), AppError> {
        self.transcript
            .lock()
            .await
            .update(self, root, source, update)
            .await
    }

    async fn accepts_native_session(&self, root: &str, source: &str) -> bool {
        self.transcript.lock().await.accepts_session(root, source)
    }

    async fn mirrored_subagent_ids(&self) -> std::collections::HashSet<String> {
        self.transcript.lock().await.mirrored_subagent_ids()
    }

    async fn has_native_background(&self) -> bool {
        self.transcript.lock().await.has_native_background()
    }

    async fn native_child_label(&self, source: &str) -> Option<String> {
        self.transcript
            .lock()
            .await
            .child_label(source)
            .map(str::to_owned)
    }

    async fn finish_transcript(&self, succeeded: bool) -> Result<(), AppError> {
        self.transcript
            .lock()
            .await
            .finish_turn(self, succeeded)
            .await
    }

    #[allow(dead_code)]
    fn note_root_mcp_tool_start(&self, call_id: &str) {
        self.mcp_router
            .note_root_mcp_tool_start(call_id, None, None);
    }

    fn note_root_mcp_tool_from_update(&self, call_id: &str, name: Option<&str>, update: &Value) {
        self.mcp_router
            .note_root_mcp_tool_from_update(call_id, name, update);
    }

    fn note_root_mcp_tool_finish(&self, call_id: &str) {
        self.mcp_router.note_root_mcp_tool_finish(call_id);
    }

    fn update_antigravity_children(&self, children: Vec<acp::antigravity::ActiveAntigravityChild>) {
        self.mcp_router.update_antigravity_children(children);
    }

    #[allow(dead_code)]
    pub(in crate::session::manager::external_agent) fn antigravity_refresh_notify(
        &self,
    ) -> Arc<tokio::sync::Notify> {
        self.mcp_router.refresh_notify()
    }

    #[allow(dead_code)]
    pub(in crate::session::manager::external_agent) fn set_antigravity_refresh_hook(
        &self,
        hook: Option<Arc<dyn Fn() + Send + Sync>>,
    ) {
        self.mcp_router.set_refresh_hook(hook);
    }

    async fn resolve_subagent_mcp_target(
        &self,
        mcp_function: &str,
        target_tool: Option<&str>,
    ) -> Option<String> {
        if self.agent != ExternalAgent::Antigravity {
            return None;
        }
        self.mcp_router
            .resolve(
                mcp_function,
                target_tool,
                std::time::Duration::from_millis(60),
            )
            .await
    }

    async fn begin_child_mcp_tool(
        &self,
        native_id: &str,
        name: String,
        input: Value,
    ) -> Result<Option<transcript::subagents::ChildMcpToolTarget>, AppError> {
        let mut transcript = self.transcript.lock().await;
        transcript
            .begin_child_mcp_tool(self, native_id, name, input)
            .await
    }

    fn child_run_control(
        &self,
        target: &transcript::subagents::ChildMcpToolTarget,
    ) -> Arc<RunControl> {
        Arc::new(RunControl {
            session: target.session_id,
            execution: target.execution_id,
            generation: target.generation,
            model: self.control.model.clone(),
            state: self.control.state.clone(),
            cancel: self.control.cancel.clone(),
            phase: StdMutex::new(agena_domain::ExecutionPhase::ExecutingTools),
            done: Notify::new(),
            budget: self.control.budget.clone(),
            failure: StdMutex::new(None),
            settled: std::sync::atomic::AtomicBool::new(false),
            stream_preempt: StdMutex::new(None),
        })
    }

    async fn begin_tool(&self, name: String, input: Value) -> Result<ToolHandle, AppError> {
        let mut transcript = self.transcript.lock().await;
        transcript.flush_messages(self).await?;
        transcript.finish_text().await?;
        let command = RequestId::new();
        let call = ToolStart {
            call_id: command.to_string(),
            name,
            input,
        };
        Ok(persist(|| self.round.begin_tool(command, call.clone()))
            .await
            .map_err(kernel_error)?
            .value)
    }

    async fn request_permission(
        &self,
        params: &Value,
        withdrawal: &CancellationToken,
    ) -> Result<Value, AppError> {
        let cancelled = || json!({"outcome": {"outcome": "cancelled"}});
        if withdrawal.is_cancelled() {
            return Ok(cancelled());
        }
        // Injected Agena MCP gateway tools (`plugins_list`, `tools_list`,
        // `tools_help`, `tools_call`) already enforce Agena's own permission
        // rules inside the MCP bridge. Auto-approve the external agent's outer
        // permission gate per-call (`allow_once`) to avoid double-prompting.
        if self
            .agena_mcp_injected
            .load(std::sync::atomic::Ordering::Acquire)
        {
            if let Some(option_id) = auto_approve_agena_mcp_permission(params) {
                tracing::debug!(
                    agent = self.agent.id(),
                    option_id,
                    "auto-approved injected Agena MCP tool permission"
                );
                return Ok(json!({"outcome": {"outcome": "selected", "optionId": option_id}}));
            }
            let tool_call = &params["toolCall"];
            let meta_keys = tool_call["_meta"]
                .as_object()
                .map(|map| map.keys().cloned().collect::<Vec<_>>())
                .unwrap_or_default();
            tracing::debug!(
                agent = self.agent.id(),
                tool_name = tool_call["name"].as_str().unwrap_or(""),
                tool_title = tool_call["title"].as_str().unwrap_or(""),
                ?meta_keys,
                "external agent permission request did not match injected Agena MCP auto-approval"
            );
        }
        let label = self.interaction_agent_label(params).await;
        let Some(PermissionInput {
            title,
            details,
            choices,
            prompt,
        }) = permission_input(params, &label)
        else {
            return Ok(cancelled());
        };
        if self
            .executor
            .plugin_manager()
            .has_subscription(agena_plugin_host::HookSubscription::PERMISSION_REQUEST)
        {
            let tool_name = extract_acp_tool_name(&params["toolCall"])
                .unwrap_or(title.as_str())
                .to_owned();
            let notify_plugin = self.executor.plugin_manager().dispatch_permission_request(
                agena_plugin_host::PermissionRequestInput {
                    session_id: self.control.session.get(),
                    tool_name,
                    action: title.clone(),
                    description: details.clone(),
                },
            );
            let decision = tokio::select! {
                biased;
                _ = withdrawal.cancelled() => return Ok(cancelled()),
                _ = self.control.cancel.cancelled() => return Ok(cancelled()),
                result = notify_plugin => result,
            };
            let _ = self
                .manager
                .flush_executor_hook_runs(&self.attempt, self.control.session, &self.executor)
                .await;
            if let Err(error) = decision {
                let deny_reason = error.diagnostic_message().to_owned();
                let tool = self
                    .begin_tool(
                        "external_agent_permission".into(),
                        json!({
                            "agent": self.agent, "operation": title, "details": details,
                        }),
                    )
                    .await?;
                let outcome = ToolResult {
                    phase: ToolPhase::Cancelled,
                    value: json!({
                        "title": title,
                        "summary": format!("Permission denied by plugin: {deny_reason}"),
                    }),
                };
                let command = RequestId::new();
                persist(|| tool.complete(command, outcome.clone()))
                    .await
                    .map_err(kernel_error)?;
                let reject = choices
                    .iter()
                    .find(|choice| choice.kind == "reject_once")
                    .or_else(|| choices.iter().find(|choice| choice.kind == "reject_always"));
                return Ok(reject.map_or_else(
                    cancelled,
                    |choice| json!({"outcome": {"outcome": "selected", "optionId": choice.id}}),
                ));
            }
        }
        if self
            .executor
            .plugin_manager()
            .has_subscription(agena_plugin_host::HookSubscription::NOTIFICATION)
        {
            self.executor
                .plugin_manager()
                .broadcast_notification(agena_plugin_host::NotificationInput {
                    kind: "external_agent_permission".into(),
                    session_id: Some(self.control.session.get()),
                    title: title.clone(),
                    message: details.clone(),
                    payload: json!({"agent": self.agent.id()}),
                })
                .await;
        }
        let tool = self
            .begin_tool(
                "external_agent_permission".into(),
                json!({
                    "agent": self.agent, "operation": title, "details": details,
                }),
            )
            .await?;
        let result = match self
            .manager
            .request_input_for_tool(
                &tool,
                &self.control,
                RequestId::new(),
                prompt,
                Some(withdrawal),
            )
            .await
        {
            Ok(result) => result,
            Err(error) => {
                let outcome = ToolResult {
                    phase: ToolPhase::Cancelled,
                    value: json!({"title": title, "summary": "Permission cancelled"}),
                };
                let command = RequestId::new();
                let _ = persist(|| tool.complete(command, outcome.clone())).await;
                return Err(error);
            }
        };
        let selection = if result.cancelled
            || result.timed_out
            || withdrawal.is_cancelled()
            || self.control.cancel.is_cancelled()
        {
            None
        } else {
            choices.iter().find(|choice| choice.label == result.reply)
        };
        let phase = match selection {
            None
            | Some(PermissionChoice {
                kind: "reject_once" | "reject_always",
                ..
            }) => ToolPhase::Cancelled,
            Some(_) => ToolPhase::Succeeded,
        };
        let summary = selection.map_or("Permission declined", |choice| choice.label.as_str());
        let outcome = ToolResult {
            phase,
            value: json!({"title": title, "summary": summary}),
        };
        let command = RequestId::new();
        persist(|| tool.complete(command, outcome.clone()))
            .await
            .map_err(kernel_error)?;
        Ok(selection.map_or_else(
            cancelled,
            |choice| json!({"outcome": {"outcome": "selected", "optionId": choice.id}}),
        ))
    }
}

struct PermissionInput<'a> {
    title: String,
    details: String,
    choices: Vec<PermissionChoice<'a>>,
    prompt: crate::part::AskUserToolInput,
}

fn permission_input<'a>(params: &'a Value, label: &str) -> Option<PermissionInput<'a>> {
    let choices = permission_choices(params["options"].as_array()?);
    if choices.is_empty() {
        return None;
    }
    let call = &params["toolCall"];
    let mut title: String = call["title"]
        .as_str()
        .unwrap_or("Tool request")
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect();
    super::results_text::truncate(&mut title, 512);
    let mut details: String = if call["rawInput"].is_null() {
        call.get("locations")
            .map(Value::to_string)
            .unwrap_or_default()
    } else {
        call["rawInput"].to_string()
    }
    .chars()
    .filter(|ch| !ch.is_control() || matches!(ch, '\n' | '\t'))
    .collect();
    super::results_text::truncate(&mut details, 6 * 1024);
    let prompt = crate::part::AskUserToolInput {
        title: format!("{label} tool permission"),
        questions: vec![UserInputQuestion {
            question: format!("{label} requests permission for {title}.\n{details}"),
            options: choices
                .iter()
                .map(|choice| UserInputOption {
                    label: choice.label.clone(),
                    description: match choice.kind {
                        "allow_always" => "Always allow".into(),
                        "allow_once" => "Allow once".into(),
                        "reject_always" => "Always reject".into(),
                        "reject_once" => "Reject once".into(),
                        _ => String::new(),
                    },
                    custom: false,
                })
                .collect(),
            header: String::new(),
            multiple: false,
            allow_custom: false,
            optional: false,
        }],
        kind: String::new(),
        body_markdown: String::new(),
        auto_resolution_ms: None,
    };
    Some(PermissionInput {
        title,
        details,
        choices,
        prompt,
    })
}

struct PermissionChoice<'a> {
    id: &'a str,
    label: String,
    kind: &'a str,
}

fn permission_choices(options: &[Value]) -> Vec<PermissionChoice<'_>> {
    let mut used_ids = std::collections::HashSet::new();
    let mut labels = std::collections::HashSet::new();
    let mut choices = Vec::new();
    for option in options.iter().take(16) {
        let Some(id) = option["optionId"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 1024)
        else {
            continue;
        };
        let Some(name) = option["name"].as_str() else {
            continue;
        };
        if !used_ids.insert(id) {
            continue;
        }
        let mut base: String = name.trim().chars().filter(|ch| !ch.is_control()).collect();
        super::results_text::truncate(&mut base, 256);
        if base.is_empty() {
            continue;
        }
        let mut label = base.clone();
        let mut suffix = 2;
        while !labels.insert(label.clone()) {
            label = format!("{base} ({suffix})");
            suffix += 1;
        }
        choices.push(PermissionChoice {
            id,
            label,
            kind: option["kind"].as_str().unwrap_or_default(),
        });
    }
    choices
}

pub(super) fn extract_acp_tool_name(tool_call: &Value) -> Option<&str> {
    tool_call["name"]
        .as_str()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .or_else(|| {
            tool_call
                .pointer("/_meta/claudeCode/toolName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
        })
        .or_else(|| {
            tool_call
                .pointer("/_meta/antigravity/toolName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
        })
        .or_else(|| {
            tool_call
                .pointer("/_meta/toolName")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|name| !name.is_empty())
        })
        .or_else(|| {
            tool_call["title"]
                .as_str()
                .and_then(extract_tool_name_from_title)
        })
}

fn strip_title_token_delimiters(token: &str) -> &str {
    let trimmed = token.trim_matches(|ch: char| {
        matches!(
            ch,
            '`' | '"' | '\'' | '(' | ')' | '[' | ']' | ':' | ',' | ';'
        )
    });
    trimmed
        .split(['(', '[', ':', ',', ';'])
        .next()
        .unwrap_or(trimmed)
        .trim_matches(|ch: char| matches!(ch, '`' | '"' | '\''))
}

fn extract_tool_name_from_title(raw_title: &str) -> Option<&str> {
    let title = raw_title.trim();
    if title.is_empty() {
        return None;
    }
    if is_injected_agena_mcp_tool_name(strip_title_token_delimiters(title)) {
        return Some(strip_title_token_delimiters(title));
    }
    for prefix in ["Run ", "Call ", "Use ", "Execute ", "Invoke "] {
        if let Some(rest) = title.strip_prefix(prefix) {
            let rest = rest.trim();
            if rest.is_empty() {
                return None;
            }
            if !rest.contains(char::is_whitespace) {
                let candidate = strip_title_token_delimiters(rest);
                if is_injected_agena_mcp_tool_name(candidate) {
                    return Some(candidate);
                }
                if prefix == "Run " {
                    return Some(rest);
                }
                return None;
            }
            if let Some(token) = rest
                .split_whitespace()
                .next()
                .map(strip_title_token_delimiters)
                .filter(|token| is_injected_agena_mcp_tool_name(token))
            {
                return Some(token);
            }
        }
    }
    None
}

fn title_matches_injected_agena_mcp(raw_title: &str) -> bool {
    let title = raw_title.trim();
    if title.is_empty() {
        return false;
    }
    if extract_tool_name_from_title(title).is_some_and(is_injected_agena_mcp_tool_name) {
        return true;
    }
    let body = ["Run ", "Call ", "Use ", "Execute ", "Invoke "]
        .into_iter()
        .find_map(|prefix| title.strip_prefix(prefix))
        .unwrap_or(title)
        .trim();
    let head = body.split(['(', '[']).next().unwrap_or(body).trim();
    for sep in [" / ", "/", ": ", ":"] {
        if let Some((server, tool)) = head.split_once(sep) {
            let server = strip_title_token_delimiters(server.trim());
            let tool = strip_title_token_delimiters(tool.split_whitespace().next().unwrap_or(""));
            if is_injected_agena_mcp_server_name(server)
                && agena_domain::ToolApiFunction::from_function_name(tool).is_some()
            {
                return true;
            }
        }
    }
    false
}

fn meta_matches_injected_agena_mcp(meta: &Value) -> bool {
    let Some(object) = meta.as_object() else {
        return false;
    };
    let server = ["mcpServerName", "serverName", "mcpServer", "server"]
        .into_iter()
        .find_map(|key| object.get(key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty());
    let tool = ["mcpToolName", "toolName", "tool", "name"]
        .into_iter()
        .find_map(|key| object.get(key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty());
    if let Some(tool) = tool
        && is_injected_agena_mcp_tool_name(tool)
    {
        return true;
    }
    if let (Some(server), Some(tool)) = (server, tool)
        && is_injected_agena_mcp_server_name(server)
        && agena_domain::ToolApiFunction::from_function_name(tool).is_some()
    {
        return true;
    }
    false
}

pub(super) fn extract_call_mcp_tool_agena_function_from_args(args: &Value) -> Option<String> {
    let object = decode_json_object_value(args)?;
    let server = ["ServerName", "serverName", "server_name", "server"]
        .into_iter()
        .find_map(|key| object.get(key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    let tool = ["ToolName", "toolName", "tool_name", "tool"]
        .into_iter()
        .find_map(|key| object.get(key).and_then(Value::as_str))
        .map(str::trim)
        .filter(|value| !value.is_empty())?;
    if is_injected_agena_mcp_server_name(server)
        && agena_domain::ToolApiFunction::from_function_name(tool).is_some()
    {
        return Some(tool.to_owned());
    }
    None
}

fn extract_call_mcp_tool_agena_function(tool_call: &Value) -> Option<String> {
    let wrapper_name = [
        "/name",
        "/_meta/antigravity/toolName",
        "/_meta/claudeCode/toolName",
        "/_meta/toolName",
    ]
    .into_iter()
    .find_map(|pointer| {
        tool_call
            .pointer(pointer)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    });
    if let Some(name) = wrapper_name
        && !name.eq_ignore_ascii_case("call_mcp_tool")
    {
        return None;
    }
    for pointer in ["/rawInput", "/args", "/input"] {
        if let Some(args) = tool_call.pointer(pointer)
            && let Some(tool) = extract_call_mcp_tool_agena_function_from_args(args)
        {
            return Some(tool);
        }
    }
    None
}

pub(super) fn is_injected_agena_mcp_tool_call(tool_call: &Value) -> bool {
    if !tool_call.is_object() {
        return false;
    }
    for pointer in [
        "/name",
        "/_meta/claudeCode/toolName",
        "/_meta/antigravity/toolName",
        "/_meta/toolName",
    ] {
        if let Some(name) = tool_call
            .pointer(pointer)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
            && is_injected_agena_mcp_tool_name(name)
        {
            return true;
        }
    }
    if extract_call_mcp_tool_agena_function(tool_call).is_some() {
        return true;
    }
    for pointer in ["/_meta/antigravity", "/_meta/claudeCode", "/_meta"] {
        if let Some(meta) = tool_call.pointer(pointer)
            && meta_matches_injected_agena_mcp(meta)
        {
            return true;
        }
    }
    tool_call["title"]
        .as_str()
        .is_some_and(title_matches_injected_agena_mcp)
}

fn is_agena_mcp_disambiguation_tag(tag: &str) -> bool {
    !tag.is_empty() && tag.len() <= 16 && tag.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn is_injected_agena_mcp_server_name(server: &str) -> bool {
    if server == "agena" {
        return true;
    }
    server
        .strip_prefix("agena_")
        .or_else(|| server.strip_prefix("agena-"))
        .is_some_and(is_agena_mcp_disambiguation_tag)
}

pub(super) fn is_injected_agena_mcp_tool_name(name: &str) -> bool {
    if let Some(rest) = name.strip_prefix("mcp__") {
        let Some((server, tool)) = rest.split_once("__") else {
            return false;
        };
        return is_injected_agena_mcp_server_name(server)
            && agena_domain::ToolApiFunction::from_function_name(tool).is_some();
    }
    if let Some(rest) = name.strip_prefix("mcp_agena_") {
        if agena_domain::ToolApiFunction::from_function_name(rest).is_some() {
            return true;
        }
        return rest.split_once('_').is_some_and(|(tag, tool)| {
            is_agena_mcp_disambiguation_tag(tag)
                && agena_domain::ToolApiFunction::from_function_name(tool).is_some()
        });
    }
    if let Some(rest) = name.strip_prefix("mcp_agena-") {
        return rest.split_once('_').is_some_and(|(tag, tool)| {
            is_agena_mcp_disambiguation_tag(tag)
                && agena_domain::ToolApiFunction::from_function_name(tool).is_some()
        });
    }
    false
}

pub(super) fn auto_approve_agena_mcp_permission(params: &Value) -> Option<&str> {
    let matched = is_injected_agena_mcp_tool_call(&params["toolCall"])
        || is_injected_agena_mcp_tool_call(&params["subject"]["toolCall"])
        || params["title"]
            .as_str()
            .is_some_and(title_matches_injected_agena_mcp);
    if !matched {
        return None;
    }
    let choices = permission_choices(params["options"].as_array()?);
    choices
        .iter()
        .find(|choice| choice.kind == "allow_once")
        .or_else(|| choices.iter().find(|choice| choice.kind == "allow_always"))
        .map(|choice| choice.id)
}

/// True when the outgoing ACP turn is a pure native `/agent:compact` command
/// (with optional compaction instructions) and no other attachments/blocks.
fn is_native_compact_turn(blocks: &[Value]) -> bool {
    if blocks.len() != 1 {
        return false;
    }
    invoked_external_agent_command(blocks).is_some_and(|name| name.eq_ignore_ascii_case("compact"))
}

/// Extract the native command name from a leading `/agent:<name>` text block.
fn invoked_external_agent_command(blocks: &[Value]) -> Option<String> {
    let block = blocks.first()?;
    if block.get("type").and_then(Value::as_str) != Some("text") {
        return None;
    }
    let text = block.get("text").and_then(Value::as_str)?;
    let input = agena_domain::external_agent_command_input(text)?;
    let name = input.split(char::is_whitespace).next()?;
    (!name.is_empty()).then(|| name.to_owned())
}

#[cfg(test)]
mod permission_tests {
    use super::*;

    #[test]
    fn detects_pure_native_compact_turn() {
        assert!(is_native_compact_turn(&[
            json!({"type": "text", "text": "/agent:compact"})
        ]));
        assert!(is_native_compact_turn(&[
            json!({"type": "text", "text": "  /AGENT:compact keep architectural decisions  "})
        ]));
        assert!(!is_native_compact_turn(&[
            json!({"type": "text", "text": "/agent:review"})
        ]));
        assert!(!is_native_compact_turn(&[
            json!({"type": "text", "text": "/compact"})
        ]));
        assert!(!is_native_compact_turn(&[
            json!({"type": "text", "text": "/agent:compact"}),
            json!({"type": "image", "data": "..."})
        ]));
        assert!(!is_native_compact_turn(&[]));
    }

    #[test]
    fn recognizes_only_exact_injected_agena_mcp_tool_names() {
        for valid in [
            "mcp_agena_plugins_list",
            "mcp_agena_tools_list",
            "mcp_agena_tools_help",
            "mcp_agena_tools_call",
            "mcp_agena_62af60cf_plugins_list",
            "mcp_agena_62af60cf_tools_list",
            "mcp_agena_62af60cf_tools_help",
            "mcp_agena_62af60cf_tools_call",
            "mcp_agena-62af60cf_plugins_list",
            "mcp__agena__plugins_list",
            "mcp__agena__tools_list",
            "mcp__agena__tools_help",
            "mcp__agena__tools_call",
            "mcp__agena_62af60cf__plugins_list",
            "mcp__agena-62af60cf__tools_call",
        ] {
            assert!(is_injected_agena_mcp_tool_name(valid), "expected {valid}");
        }
        for invalid in [
            "mcp_agena_exec_shell",
            "mcp_agena_62af60cf_exec_shell",
            "mcp_agena_github_tools_call",
            "mcp_agena_0123456789abcdef0_tools_call",
            "mcp__agena__custom",
            "mcp__agena_github__tools_call",
            "mcp_github_plugins_list",
            "plugins_list",
            "run_command",
            "",
        ] {
            assert!(
                !is_injected_agena_mcp_tool_name(invalid),
                "unexpected match for {invalid}"
            );
        }
    }

    #[test]
    fn auto_approve_prefers_allow_once_for_agena_mcp_and_ignores_native_tools() {
        let agy_payload = json!({
            "sessionId": "s1",
            "toolCall": {
                "toolCallId": "call_1",
                "name": "mcp_agena_plugins_list",
                "title": "Run mcp_agena_plugins_list",
                "kind": "other"
            },
            "options": [
                {"optionId": "always", "name": "Always allow", "kind": "allow_always"},
                {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                {"optionId": "deny", "name": "Deny", "kind": "reject_once"}
            ]
        });
        assert_eq!(
            auto_approve_agena_mcp_permission(&agy_payload),
            Some("allow")
        );

        let fallback_always = json!({
            "toolCall": {"_meta": {"claudeCode": {"toolName": "mcp__agena__tools_call"}}},
            "options": [
                {"optionId": "always", "name": "Always allow", "kind": "allow_always"},
                {"optionId": "deny", "name": "Deny", "kind": "reject_once"}
            ]
        });
        assert_eq!(
            auto_approve_agena_mcp_permission(&fallback_always),
            Some("always")
        );

        let native_tool = json!({
            "toolCall": {"name": "run_command", "title": "Run shell command"},
            "options": [{"optionId": "allow", "name": "Allow", "kind": "allow_once"}]
        });
        assert_eq!(auto_approve_agena_mcp_permission(&native_tool), None);

        let third_party_mcp = json!({
            "toolCall": {"name": "mcp_github_create_issue", "title": "Run mcp_github_create_issue"},
            "options": [{"optionId": "allow", "name": "Allow", "kind": "allow_once"}]
        });
        assert_eq!(auto_approve_agena_mcp_permission(&third_party_mcp), None);

        let empty_name_antigravity_meta = json!({
            "toolCall": {
                "name": "   ",
                "_meta": {"antigravity": {"toolName": "mcp_agena_tools_call"}},
                "title": "Run tool"
            },
            "options": [{"optionId": "allow", "name": "Allow", "kind": "allow_once"}]
        });
        assert_eq!(
            auto_approve_agena_mcp_permission(&empty_name_antigravity_meta),
            Some("allow")
        );

        let empty_name_title_with_args = json!({
            "toolCall": {
                "name": "",
                "title": "Run mcp_agena_62af60cf_tools_call (plugin=fs)"
            },
            "options": [{"optionId": "allow", "name": "Allow", "kind": "allow_once"}]
        });
        assert_eq!(
            auto_approve_agena_mcp_permission(&empty_name_title_with_args),
            Some("allow")
        );

        assert_eq!(
            extract_acp_tool_name(&json!({"name": "", "title": "Run ls -la"})),
            None
        );

        let generic_name_with_antigravity_meta = json!({
            "toolCall": {
                "name": "other",
                "_meta": {"antigravity": {"toolName": "mcp_agena_tools_call"}},
                "title": "Run tool"
            },
            "options": [{"optionId": "allow", "name": "Allow", "kind": "allow_once"}]
        });
        assert_eq!(
            auto_approve_agena_mcp_permission(&generic_name_with_antigravity_meta),
            Some("allow")
        );

        let server_and_tool_meta = json!({
            "toolCall": {
                "name": "tools_call",
                "_meta": {"antigravity": {"mcpServerName": "agena_62af60cf", "toolName": "tools_call"}},
                "title": "MCP tool"
            },
            "options": [{"optionId": "allow", "name": "Allow", "kind": "allow_once"}]
        });
        assert_eq!(
            auto_approve_agena_mcp_permission(&server_and_tool_meta),
            Some("allow")
        );

        let third_party_server_meta = json!({
            "toolCall": {
                "name": "tools_call",
                "_meta": {"antigravity": {"mcpServerName": "github", "toolName": "tools_call"}},
                "title": "MCP tool"
            },
            "options": [{"optionId": "allow", "name": "Allow", "kind": "allow_once"}]
        });
        assert_eq!(
            auto_approve_agena_mcp_permission(&third_party_server_meta),
            None
        );

        for title in [
            "mcp_agena_tools_call",
            "Run mcp_agena_tools_call(tool=fs.read)",
            "Call `mcp_agena_62af60cf_tools_list`",
            "agena / tools_help",
            "agena_62af60cf: plugins_list",
        ] {
            let payload = json!({
                "toolCall": {"name": "mcp", "title": title},
                "options": [{"optionId": "allow", "name": "Allow", "kind": "allow_once"}]
            });
            assert_eq!(
                auto_approve_agena_mcp_permission(&payload),
                Some("allow"),
                "expected auto-approval for title {title:?}"
            );
        }

        // ACP v2 normalized permission payload where top-level `title` overwrote
        // `toolCall.title`, while `subject.toolCall` still carries the real tool.
        let v2_overwritten_title = json!({
            "title": "Allow tool execution?",
            "toolCall": {"title": "Allow tool execution?"},
            "subject": {
                "type": "tool_call",
                "toolCall": {"title": "Run mcp_agena_tools_call"}
            },
            "options": [{"optionId": "allow", "name": "Allow", "kind": "allow_once"}]
        });
        assert_eq!(
            auto_approve_agena_mcp_permission(&v2_overwritten_title),
            Some("allow")
        );
    }

    #[tokio::test]
    async fn mcp_router_does_not_misroute_early_parent_tool_to_alive_child() {
        let router = McpSubagentRouter::default();
        router.update_antigravity_children(vec![acp::antigravity::ActiveAntigravityChild {
            native_id: "child-1".into(),
            alive: true,
            last_activity_seq: 42,
            recent_mcp_hints: Vec::new(),
        }]);

        // Even when the parent's ACP tool_call frame arrives after the grace
        // window, an alive child without a matching hint must never steal the
        // parent's MCP request.
        let routed = router
            .resolve(
                "tools_call",
                Some("fs.read"),
                std::time::Duration::from_millis(20),
            )
            .await;
        assert_eq!(routed, None);
    }

    #[tokio::test]
    async fn mcp_router_routes_concurrent_child_tool_while_parent_mcp_is_in_flight() {
        let router = McpSubagentRouter::default();
        router.note_root_mcp_tool_start(
            "root-call-1",
            Some("mcp_agena_tools_call"),
            Some("shell.exec"),
        );
        router.update_antigravity_children(vec![acp::antigravity::ActiveAntigravityChild {
            native_id: "child-a".into(),
            alive: true,
            last_activity_seq: 10,
            recent_mcp_hints: vec![acp::antigravity::AntigravityMcpHint {
                seq: 1,
                mcp_function: "mcp_agena_62af60cf_tools_call".into(),
                target_tool: Some("agena.fs.read".into()),
            }],
        }]);

        // Child request matches child's normalized hint and does not conflict
        // with the parent's in-flight shell.exec call.
        let child_routed = router
            .resolve(
                "tools_call",
                Some("fs.read"),
                std::time::Duration::from_millis(20),
            )
            .await;
        assert_eq!(child_routed.as_deref(), Some("child-a"));

        // Parent's own shell.exec request still stays on root.
        let root_routed = router
            .resolve(
                "tools_call",
                Some("shell.exec"),
                std::time::Duration::from_millis(20),
            )
            .await;
        assert_eq!(root_routed, None);
    }

    #[tokio::test]
    async fn mcp_router_consumes_hints_and_dedupes_repeated_polls() {
        let router = McpSubagentRouter::default();
        let single_hint = vec![acp::antigravity::AntigravityMcpHint {
            seq: 1,
            mcp_function: "mcp__agena__tools_call".into(),
            target_tool: Some("mcp_agena_fs.read".into()),
        }];
        router.update_antigravity_children(vec![acp::antigravity::ActiveAntigravityChild {
            native_id: "child-a".into(),
            alive: true,
            last_activity_seq: 1,
            recent_mcp_hints: single_hint.clone(),
        }]);

        // First call consumes the hint.
        assert_eq!(
            router
                .resolve(
                    "tools_call",
                    Some("fs.read"),
                    std::time::Duration::from_millis(10),
                )
                .await
                .as_deref(),
            Some("child-a")
        );

        // A repeated poll with the same snapshot must not re-arm the consumed hint.
        router.update_antigravity_children(vec![acp::antigravity::ActiveAntigravityChild {
            native_id: "child-a".into(),
            alive: true,
            last_activity_seq: 1,
            recent_mcp_hints: single_hint.clone(),
        }]);
        assert_eq!(
            router
                .resolve(
                    "tools_call",
                    Some("fs.read"),
                    std::time::Duration::from_millis(10),
                )
                .await,
            None
        );

        // When a second real hint is appended on disk, only the new suffix is queued.
        let mut two_hints = single_hint;
        two_hints.push(acp::antigravity::AntigravityMcpHint {
            seq: 2,
            mcp_function: "agena.tools_call".into(),
            target_tool: Some("fs.read".into()),
        });
        router.update_antigravity_children(vec![acp::antigravity::ActiveAntigravityChild {
            native_id: "child-a".into(),
            alive: true,
            last_activity_seq: 2,
            recent_mcp_hints: two_hints,
        }]);
        assert_eq!(
            router
                .resolve(
                    "tools_call",
                    Some("fs.read"),
                    std::time::Duration::from_millis(10),
                )
                .await
                .as_deref(),
            Some("child-a")
        );
    }

    #[tokio::test]
    async fn mcp_router_wakes_immediately_on_root_notify_and_refresh_signal() {
        let router = Arc::new(McpSubagentRouter::default());
        router.update_antigravity_children(vec![acp::antigravity::ActiveAntigravityChild {
            native_id: "child-a".into(),
            alive: true,
            last_activity_seq: 1,
            recent_mcp_hints: Vec::new(),
        }]);

        // Verify immediate refresh signal wakes a waiting resolver well before
        // the grace window expires.
        let refresh = router.refresh_notify();
        let router_bg = router.clone();
        let responder = tokio::spawn(async move {
            refresh.notified().await;
            router_bg.update_antigravity_children(vec![acp::antigravity::ActiveAntigravityChild {
                native_id: "child-a".into(),
                alive: true,
                last_activity_seq: 2,
                recent_mcp_hints: vec![acp::antigravity::AntigravityMcpHint {
                    seq: 1,
                    mcp_function: "tools_call".into(),
                    target_tool: Some("fs.grep".into()),
                }],
            }]);
        });

        let start = tokio::time::Instant::now();
        let routed = router
            .resolve(
                "tools_call",
                Some("fs.grep"),
                std::time::Duration::from_millis(500),
            )
            .await;
        responder.await.expect("refresh responder joined");
        assert_eq!(routed.as_deref(), Some("child-a"));
        assert!(
            start.elapsed() < std::time::Duration::from_millis(200),
            "expected immediate wakeup via refresh signal, took {:?}",
            start.elapsed()
        );

        // Verify root_mcp_tool_start wakes resolver immediately with no lost wakeup.
        let router_root = router.clone();
        let refresh2 = router.refresh_notify();
        let root_task = tokio::spawn(async move {
            refresh2.notified().await;
            router_root.note_root_mcp_tool_start(
                "root-2",
                Some("mcp_agena_tools_call"),
                Some("fs.read"),
            );
        });
        let start_root = tokio::time::Instant::now();
        let routed_root = router
            .resolve(
                "tools_call",
                Some("fs.read"),
                std::time::Duration::from_millis(500),
            )
            .await;
        root_task.await.expect("root notifier joined");
        assert_eq!(routed_root, None);
        assert!(
            start_root.elapsed() < std::time::Duration::from_millis(200),
            "expected immediate wakeup on root start, took {:?}",
            start_root.elapsed()
        );
    }

    #[test]
    fn first_frame_terminal_root_mcp_tool_does_not_leak_in_flight_set() {
        let router = McpSubagentRouter::default();
        for status in ["completed", "failed", "cancelled"] {
            let update = json!({
                "toolCallId": format!("call-{status}"),
                "name": "mcp_agena_tools_call",
                "status": status,
                "rawInput": {"tool": "fs.read"}
            });
            router.note_root_mcp_tool_from_update(
                update["toolCallId"].as_str().unwrap(),
                Some("mcp_agena_tools_call"),
                &update,
            );
            assert!(
                !router.has_root_mcp_in_flight(),
                "terminal first frame ({status}) must not leak root_mcp_calls"
            );
        }

        let in_progress = json!({
            "toolCallId": "call-running",
            "name": "mcp_agena_tools_call",
            "status": "in_progress",
            "rawInput": {"tool": "fs.read"}
        });
        router.note_root_mcp_tool_from_update(
            "call-running",
            Some("mcp_agena_tools_call"),
            &in_progress,
        );
        assert!(router.has_root_mcp_in_flight());
        router.note_root_mcp_tool_finish("call-running");
        assert!(!router.has_root_mcp_in_flight());
    }

    #[test]
    fn mirrored_acp_subagent_read_only_detection_and_capabilities() {
        let mirrored = agena_storage::kernel::SessionConfiguration {
            parent_session_id: Some(SessionId::try_from(1).unwrap()),
            relation_kind: agena_domain::SessionRelationKind::Subagent,
            external_agent: Some(ExternalAgent::Antigravity),
            external_agent_mirrored: true,
            ..Default::default()
        };
        assert!(is_mirrored_acp_subagent(&mirrored));

        let root_acp = agena_storage::kernel::SessionConfiguration {
            relation_kind: agena_domain::SessionRelationKind::Root,
            external_agent: Some(ExternalAgent::Antigravity),
            ..Default::default()
        };
        assert!(!is_mirrored_acp_subagent(&root_acp));

        let native_subagent = agena_storage::kernel::SessionConfiguration {
            parent_session_id: Some(SessionId::try_from(1).unwrap()),
            relation_kind: agena_domain::SessionRelationKind::Subagent,
            external_agent: None,
            ..Default::default()
        };
        assert!(!is_mirrored_acp_subagent(&native_subagent));

        let caps = acp::AcpClient::read_only_mirror_capabilities();
        assert!(!caps.continue_conversation);
        assert!(!caps.fork);
        assert!(!caps.fork_before_message);
        assert!(!caps.rewind_before_message);
        assert!(!caps.close);
        assert!(!caps.delete);
        assert!(!caps.title);
        assert!(!caps.additional_directories);
        assert!(!caps.system_prompt);

        let err = mirrored_subagent_read_only_error();
        assert!(matches!(err, AppError::Config(_)));
        assert!(err.to_string().contains("read-only"));
        assert!(err.to_string().contains("parent session"));
    }

    #[tokio::test]
    async fn mcp_router_weak_hint_requires_unique_candidate_and_idle_root() {
        let router = McpSubagentRouter::default();
        let hook_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let hook_calls_clone = hook_calls.clone();
        router.set_refresh_hook(Some(Arc::new(move || {
            hook_calls_clone.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })));

        // Ambiguous weak hints across two children must stay on root.
        router.update_antigravity_children(vec![
            acp::antigravity::ActiveAntigravityChild {
                native_id: "child-1".into(),
                alive: true,
                last_activity_seq: 10,
                recent_mcp_hints: vec![acp::antigravity::AntigravityMcpHint {
                    seq: 1,
                    mcp_function: "tools_call".into(),
                    target_tool: None,
                }],
            },
            acp::antigravity::ActiveAntigravityChild {
                native_id: "child-2".into(),
                alive: true,
                last_activity_seq: 20,
                recent_mcp_hints: vec![acp::antigravity::AntigravityMcpHint {
                    seq: 1,
                    mcp_function: "tools_call".into(),
                    target_tool: None,
                }],
            },
        ]);
        assert_eq!(
            router
                .resolve(
                    "tools_call",
                    Some("fs.read"),
                    std::time::Duration::from_millis(10),
                )
                .await,
            None
        );
        assert!(hook_calls.load(std::sync::atomic::Ordering::SeqCst) >= 1);

        // With a single alive weak-matching candidate and no root in-flight
        // calls, it routes to that unique child and consumes the weak hint.
        router.update_antigravity_children(vec![acp::antigravity::ActiveAntigravityChild {
            native_id: "child-only".into(),
            alive: true,
            last_activity_seq: 30,
            recent_mcp_hints: vec![acp::antigravity::AntigravityMcpHint {
                seq: 1,
                mcp_function: "tools_call".into(),
                target_tool: None,
            }],
        }]);
        assert_eq!(
            router
                .resolve(
                    "tools_call",
                    Some("fs.read"),
                    std::time::Duration::from_millis(10),
                )
                .await
                .as_deref(),
            Some("child-only")
        );
        // Weak hint is consumed so a subsequent call stays on root.
        assert_eq!(
            router
                .resolve(
                    "tools_call",
                    Some("fs.read"),
                    std::time::Duration::from_millis(10),
                )
                .await,
            None
        );
    }

    #[tokio::test]
    async fn mcp_router_routes_over_20_consecutive_identical_tool_calls_by_seq() {
        let router = McpSubagentRouter::default();
        let mut window = std::collections::VecDeque::new();
        for seq in 1..=24u64 {
            if window.len() >= 16 {
                window.pop_front();
            }
            window.push_back(acp::antigravity::AntigravityMcpHint {
                seq,
                mcp_function: "tools_call".into(),
                target_tool: Some("fs.read".into()),
            });
            router.update_antigravity_children(vec![acp::antigravity::ActiveAntigravityChild {
                native_id: "child-loop".into(),
                alive: true,
                last_activity_seq: seq,
                recent_mcp_hints: window.iter().cloned().collect(),
            }]);
            let routed = router
                .resolve(
                    "tools_call",
                    Some("fs.read"),
                    std::time::Duration::from_millis(10),
                )
                .await;
            assert_eq!(
                routed.as_deref(),
                Some("child-loop"),
                "identical MCP call #{seq} must route cleanly past 16-item ring cap"
            );
        }
        // Without a new seq, no extra hint should remain.
        assert_eq!(
            router
                .resolve(
                    "tools_call",
                    Some("fs.read"),
                    std::time::Duration::from_millis(10),
                )
                .await,
            None
        );
    }

    #[tokio::test]
    async fn mcp_router_triggers_refresh_when_no_children_discovered_yet() {
        let router = Arc::new(McpSubagentRouter::default());
        let refresh = router.refresh_notify();
        let router_bg = router.clone();
        let responder = tokio::spawn(async move {
            refresh.notified().await;
            router_bg.update_antigravity_children(vec![acp::antigravity::ActiveAntigravityChild {
                native_id: "child-newly-discovered".into(),
                alive: true,
                last_activity_seq: 1,
                recent_mcp_hints: vec![acp::antigravity::AntigravityMcpHint {
                    seq: 1,
                    mcp_function: "tools_call".into(),
                    target_tool: Some("fs.read".into()),
                }],
            }]);
        });

        let start = tokio::time::Instant::now();
        let routed = router
            .resolve(
                "tools_call",
                Some("fs.read"),
                std::time::Duration::from_millis(500),
            )
            .await;
        responder.await.expect("refresh responder joined");
        assert_eq!(routed.as_deref(), Some("child-newly-discovered"));
        assert!(
            start.elapsed() < std::time::Duration::from_millis(200),
            "expected immediate discovery via refresh signal, took {:?}",
            start.elapsed()
        );

        // When root has an in-flight matching call and no children are alive,
        // resolve returns None immediately without waiting for the grace window.
        let router_root = McpSubagentRouter::default();
        let _keep_refresh = router_root.refresh_notify();
        router_root.note_root_mcp_tool_start(
            "root-1",
            Some("mcp_agena_tools_call"),
            Some("fs.read"),
        );
        let start_root = tokio::time::Instant::now();
        assert_eq!(
            router_root
                .resolve(
                    "tools_call",
                    Some("fs.read"),
                    std::time::Duration::from_millis(500),
                )
                .await,
            None
        );
        assert!(start_root.elapsed() < std::time::Duration::from_millis(100));
    }

    #[test]
    fn call_mcp_tool_wrapper_for_agena_is_detected_auto_approved_and_tracked() {
        let agena_call = serde_json::json!({
            "name": "call_mcp_tool",
            "title": "MCP Tool plugins_list",
            "args": {
                "Arguments": {},
                "ServerName": "agena",
                "ToolName": "plugins_list"
            },
            "rawInput": {
                "Arguments": {},
                "ServerName": "agena",
                "ToolName": "plugins_list"
            }
        });
        assert!(is_injected_agena_mcp_tool_call(&agena_call));

        let disambiguated_call = serde_json::json!({
            "name": "call_mcp_tool",
            "title": "MCP Tool tools_call",
            "rawInput": {
                "Arguments": {
                    "tool": "agena.shell.exec",
                    "input": { "command": "pwd" }
                },
                "ServerName": "agena_1a2b3c4d",
                "ToolName": "tools_call"
            }
        });
        assert!(is_injected_agena_mcp_tool_call(&disambiguated_call));
        assert_eq!(
            extract_acp_mcp_target_tool(&disambiguated_call).as_deref(),
            Some("agena.shell.exec")
        );

        let third_party_call = serde_json::json!({
            "name": "call_mcp_tool",
            "title": "MCP Tool plugins_list",
            "rawInput": {
                "Arguments": {},
                "ServerName": "github",
                "ToolName": "plugins_list"
            }
        });
        assert!(!is_injected_agena_mcp_tool_call(&third_party_call));

        let agena_perm = serde_json::json!({
            "toolCall": agena_call,
            "options": [
                { "optionId": "allow-once", "name": "Allow once", "kind": "allow_once" },
                { "optionId": "reject-once", "name": "Reject once", "kind": "reject_once" }
            ]
        });
        assert_eq!(
            auto_approve_agena_mcp_permission(&agena_perm),
            Some("allow-once")
        );

        let third_party_perm = serde_json::json!({
            "toolCall": third_party_call,
            "options": [
                { "optionId": "allow-once", "name": "Allow once", "kind": "allow_once" }
            ]
        });
        assert_eq!(auto_approve_agena_mcp_permission(&third_party_perm), None);

        let router = McpSubagentRouter::default();
        router.note_root_mcp_tool_from_update("tc-1", Some("call_mcp_tool"), &disambiguated_call);
        assert!(router.has_root_mcp_in_flight());
        router.note_root_mcp_tool_from_update(
            "tc-1",
            Some("call_mcp_tool"),
            &serde_json::json!({ "status": "completed" }),
        );
        assert!(!router.has_root_mcp_in_flight());
    }

    #[test]
    fn call_mcp_tool_handles_double_encoded_json_strings_and_status_variants() {
        let string_wrapped = serde_json::json!({
            "name": "call_mcp_tool",
            "rawInput": r#"{"ServerName":"agena","ToolName":"tools_call","Arguments":"{\"tool\":\"agena.shell.exec\",\"input\":{\"command\":\"pwd\"}}"}"#
        });
        assert!(is_injected_agena_mcp_tool_call(&string_wrapped));
        assert_eq!(
            extract_acp_mcp_target_tool(&string_wrapped).as_deref(),
            Some("agena.shell.exec")
        );

        assert_eq!(
            acp_tool_status_phase(Some("COMPLETED")),
            Some(ToolPhase::Succeeded)
        );
        assert_eq!(
            acp_tool_status_phase(Some("succeeded")),
            Some(ToolPhase::Succeeded)
        );
        assert_eq!(
            acp_tool_status_phase(Some("FAILED")),
            Some(ToolPhase::Failed)
        );
        assert_eq!(
            acp_tool_status_phase(Some("error")),
            Some(ToolPhase::Failed)
        );
        assert_eq!(
            acp_tool_status_phase(Some("CANCELED")),
            Some(ToolPhase::Cancelled)
        );
        assert_eq!(
            acp_tool_status_phase(Some("canceled")),
            Some(ToolPhase::Cancelled)
        );
        assert_eq!(
            acp_tool_status_phase(Some("cancelled")),
            Some(ToolPhase::Cancelled)
        );
        assert_eq!(acp_tool_status_phase(Some("in_progress")), None);
    }
}
