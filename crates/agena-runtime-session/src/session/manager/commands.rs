use super::session_start::SessionStartPreparation;
use super::*;
use crate::session::usage as context_usage;
use crate::{
    SessionExecutionCommandError, SessionExecutionCommandOutcome, SessionExecutionCommandService,
};
use agena_domain::{
    CancellationOutcome, CancellationResult, PermissionMode, PermissionReplyKind, PermissionScope,
    UserInputReplyKind,
};
use agena_plugin_host::sdk::{
    HookSubscription, SessionStartInput, SessionStartPatch, SessionStartSource,
};

impl SessionManager {
    pub async fn prepare_session_profile(
        &self,
        workspace_id: Option<i64>,
        mut configuration: SessionConfiguration,
        requested: Option<String>,
        use_default: bool,
    ) -> Result<SessionConfiguration, AppError> {
        if let Some(agent) = configuration.external_agent.as_ref() {
            if !self.is_acp_scope() {
                return Err(AppError::Config("Open this agent in ACP sessions.".into()));
            }
            self.resolve_external_agent(agent)?;
            let workspace = workspace_id.ok_or_else(|| {
                AppError::Config("ACP sessions require a project workspace.".into())
            })?;
            self.workspace_root_by_id(workspace).await?;
        }
        let state = if workspace_id.is_some() {
            self.state.load_full()
        } else {
            self.global_state.load_full()
        };
        let validate_mode =
            requested.is_some() || (use_default && configuration.parent_session_id.is_none());
        if let Some(name) = requested {
            let name = name.trim().to_owned();
            configuration.profile = (!name.is_empty()).then_some(name);
        } else if use_default && configuration.parent_session_id.is_none() {
            configuration.profile = Some(
                if configuration.relation_kind.is_subagent() {
                    state
                        .config
                        .default_subagent_profile
                        .as_deref()
                        .unwrap_or(agena_runtime_config::DEFAULT_SUBAGENT_PROFILE)
                } else {
                    state
                        .config
                        .default_profile
                        .as_deref()
                        .unwrap_or(agena_runtime_config::MAIN_AGENT_PROFILE)
                }
                .to_owned(),
            );
        }
        // Resolution fails closed when a saved profile was removed or renamed.
        if configuration.profile.is_none() && configuration.owner.is_some() {
            self.conversation_profile(&configuration, &state).await?;
        } else if validate_mode {
            state
                .config
                .validate_session_profile(
                    configuration.profile.as_deref(),
                    configuration.relation_kind,
                )
                .map_err(AppError::Config)?;
        } else {
            state
                .config
                .resolve_session_profile(
                    configuration.profile.as_deref(),
                    configuration.relation_kind,
                )
                .map_err(AppError::Config)?;
        }
        self.validate_session_permission_configuration(workspace_id, &configuration)
            .await?;
        Ok(configuration)
    }

    /// Change the selected profile atomically without replacing independent
    /// session prompt/permission/model overrides. This also repairs missing profiles.
    pub async fn set_session_profile(
        &self,
        id: i64,
        profile: Option<String>,
    ) -> Result<(), AppError> {
        let session = session_id(id)?;
        let snapshot = self
            .kernel()
            .reader
            .control_snapshot(session, 1)
            .await
            .map_err(kernel_error)?;
        let selected = profile.unwrap_or_default();
        self.prepare_session_profile(
            snapshot.metadata.workspace_id,
            snapshot.configuration.clone(),
            Some(selected.clone()),
            false,
        )
        .await?;
        self.kernel()
            .sessions
            .update_metadata(
                RequestId::new(),
                session,
                MetadataChange {
                    expected_version: Some(snapshot.metadata.metadata_version.get()),
                    profile: Some(selected),
                    ..Default::default()
                },
            )
            .await
            .map_err(kernel_error)?;
        if self.is_acp_scope() {
            self.sync_persisted_acp_session_permissions(session).await;
        }
        Ok(())
    }

    pub async fn create_session(&self, request: SessionCreateRequest) -> Result<Session, AppError> {
        let manager = self.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let result = manager.create_session_inner(request).await;
            let _ = tx.send(result);
        });
        rx.await
            .map_err(|_| AppError::Internal("session creation supervisor stopped".into()))?
    }
    async fn create_session_inner(
        &self,
        request: SessionCreateRequest,
    ) -> Result<Session, AppError> {
        let workspace = self.current_workspace_id().await?;
        let state = self.state.load_full();
        let parent = request.parent_session_id.map(session_id).transpose()?;
        let mut configuration = SessionConfiguration {
            title_state: if request.auto_title {
                SessionTitleState::automatic()
            } else {
                Default::default()
            },
            parent_session_id: parent,
            relation_kind: if parent.is_some() {
                agena_domain::SessionRelationKind::Child
            } else {
                agena_domain::SessionRelationKind::Root
            },
            effective_workspace_root: Some(state.executor.workspace_root().to_path_buf()),
            ..Default::default()
        };
        if let Some(parent) = parent {
            self.require_writable_bot_history(parent.get()).await?;
            let inherited = self
                .kernel()
                .reader
                .configuration(parent)
                .await
                .map_err(kernel_error)?;
            configuration.permission = inherited.permission.clone();
            configuration.permission_ceiling = inherited.permission_ceiling.clone();
            configuration.permission_ceiling_layers = inherited.permission_ceiling_layers.clone();
            configuration.profile = inherited.profile.clone();
            configuration.selection_defaults = inherited.selection_defaults.clone();
        }
        configuration = self
            .prepare_session_profile(Some(workspace), configuration, request.profile, true)
            .await?;
        let command = RequestId::new();
        let metadata = persist(|| {
            self.kernel().sessions.create_configured(
                command,
                workspace,
                request.title.clone(),
                configuration.clone(),
            )
        })
        .await
        .map_err(kernel_error)?
        .value;
        self.start_session_plugins(metadata.id, SessionStartSource::Startup)
            .await?;
        self.get_session(metadata.id.get()).await
    }

    async fn start_session_plugins(
        &self,
        session: SessionId,
        source: SessionStartSource,
    ) -> Result<(), AppError> {
        let state = self.state_for_session(session).await?;
        self.track_imported_config_session(session);
        if !state
            .executor
            .plugin_manager()
            .has_subscription(HookSubscription::SESSION_START)
        {
            return Ok(());
        }
        let options = self
            .options_for_session(session, &ExecutionSelection::default())
            .await
            .ok();
        let model = options.as_ref().map(|options| &options.model);
        if let Some(patch) = self
            .run_session_start_hooks(session, &state, source, model)
            .await?
        {
            self.deliver_session_start_context(session, patch.additional_context)
                .await?;
            self.remember_session_start(session, patch.stop_reason);
            if let Some(message) = patch.initial_user_message {
                if let Some(options) = options {
                    self.submit(crate::SessionUserRunRequest::new(
                        session.get(),
                        options,
                        ComposerDocument(vec![ComposerNode::Text { text: message }]),
                    ))
                    .await?;
                } else {
                    let command = RequestId::new();
                    let delivery = format!(
                        "session-start-message:{}:{}",
                        session.get(),
                        uuid::Uuid::new_v4()
                    );
                    persist(|| {
                        self.kernel().executor.deliver(
                            command,
                            session,
                            delivery.clone(),
                            serde_json::json!({"text":message,"wake":false}),
                        )
                    })
                    .await
                    .map_err(kernel_error)?;
                }
            }
        }
        Ok(())
    }

    pub(super) async fn prepare_session_start(
        &self,
        control: &RunControl,
        state: &ExecutionState,
        model: &ModelRef,
    ) -> Result<SessionStartPreparation, AppError> {
        let session = control.session;
        self.track_imported_config_session(session);
        if let Some(stop) = self
            .plugin_session_starts
            .lock()
            .get(&session)
            .map(|pending| pending.front().cloned())
        {
            return Ok(SessionStartPreparation::Ready(stop));
        }
        if !state
            .executor
            .plugin_manager()
            .has_subscription(HookSubscription::SESSION_START)
        {
            return Ok(SessionStartPreparation::Ready(None));
        }
        let snapshot = read_with_busy_retry(session, "session_start", || {
            self.kernel().reader.control_snapshot(session, 1)
        })
        .await?;
        if snapshot.configuration.message_queue_paused {
            return Ok(SessionStartPreparation::QueuePaused);
        }
        let execution = read_with_busy_retry(session, "execution", || {
            self.kernel().reader.execution(session, control.execution)
        })
        .await?;
        if execution.generation != control.generation || execution.phase != ExecutionPhase::Queued {
            return Ok(SessionStartPreparation::Superseded);
        }
        let patch = tokio::select! {
            biased;
            _ = control.cancel.cancelled() => return Err(AppError::Cancelled),
            patch = self.dispatch_session_start_hooks(
                &snapshot, state, SessionStartSource::Resume, Some(model),
            ) => patch?,
        };
        let patch = patch.unwrap_or_default();
        self.deliver_session_start_context(session, patch.additional_context)
            .await?;
        Ok(SessionStartPreparation::Ready(
            self.remember_session_start(session, patch.stop_reason),
        ))
    }

    pub(super) async fn run_session_start_hooks(
        &self,
        session: SessionId,
        state: &ExecutionState,
        source: SessionStartSource,
        model: Option<&ModelRef>,
    ) -> Result<Option<SessionStartPatch>, AppError> {
        let plugins = state.executor.plugin_manager();
        if !plugins.has_subscription(HookSubscription::SESSION_START) {
            return Ok(None);
        }
        let snapshot = read_with_busy_retry(session, "session_start", || {
            self.kernel().reader.control_snapshot(session, 1)
        })
        .await?;
        self.dispatch_session_start_hooks(&snapshot, state, source, model)
            .await
    }

    async fn dispatch_session_start_hooks(
        &self,
        snapshot: &SessionControlSnapshot,
        state: &ExecutionState,
        source: SessionStartSource,
        model: Option<&ModelRef>,
    ) -> Result<Option<SessionStartPatch>, AppError> {
        use agena_storage::kernel::SessionTitleSource;

        let plugins = state.executor.plugin_manager();
        let session = snapshot.metadata.id;
        if matches!(
            source,
            SessionStartSource::Compact | SessionStartSource::Fork | SessionStartSource::Resume
        ) && (snapshot.metadata.workspace_id.is_none()
            || snapshot.configuration.owner.is_some()
            || snapshot.configuration.relation_kind.is_subagent()
            || snapshot
                .configuration
                .conversation
                .as_ref()
                .is_some_and(|conversation| conversation.is_read_only()))
        {
            return Ok(None);
        }
        if source == SessionStartSource::Resume
            && snapshot.summary.created_at_ms >= self.started_at_ms
        {
            return Ok(None);
        }
        let session_title = (snapshot.configuration.title_state.source
            == SessionTitleSource::Manual
            && !snapshot.metadata.title.trim().is_empty())
        .then(|| snapshot.metadata.title.clone());
        let agent_type = snapshot.configuration.profile.as_ref().and_then(|profile| {
            let resolved = plugins.imported_subagent_type(profile);
            (resolved != *profile).then_some(resolved)
        });
        let resumed_cache = if matches!(
            source,
            SessionStartSource::Resume | SessionStartSource::Fork
        ) {
            self.session_start_cache_context(session, state, model)
                .await
        } else {
            None
        };
        let input = SessionStartInput {
            session_id: session.get(),
            source,
            workspace_root: snapshot
                .configuration
                .effective_workspace_root
                .as_deref()
                .unwrap_or_else(|| state.executor.workspace_root())
                .to_string_lossy()
                .into_owned(),
            model: model.map(|model| model.model_id.to_string()),
            session_title,
            agent_type,
            resumed_cache,
        };
        let Ok(patch) = plugins.dispatch_session_start(input).await else {
            return Ok(None);
        };
        if patch.reload_skills
            && snapshot.metadata.workspace_id.is_some()
            && let Err(error) = Box::pin(self.invoke_imported_hook_tool(
                session.get(),
                "agena.commands.refresh",
                serde_json::json!({}),
            ))
            .await
        {
            tracing::debug!(session_id = session.get(), %error, "could not refresh the session skill and command catalog");
        }
        if let Some(title) = &patch.session_title
            && title != &snapshot.metadata.title
            && matches!(
                source,
                SessionStartSource::Startup | SessionStartSource::Resume | SessionStartSource::Fork
            )
        {
            let change = MetadataChange {
                title: Some(title.clone()),
                expected_version: Some(snapshot.metadata.metadata_version.get()),
                ..Default::default()
            };
            let command = RequestId::new();
            if let Err(error) = persist(|| {
                self.kernel()
                    .sessions
                    .update_metadata(command, session, change.clone())
            })
            .await
            {
                tracing::warn!(session_id = session.get(), %error, "could not apply SessionStart title");
            }
        }
        Ok(Some(patch))
    }

    pub(super) async fn deliver_session_start_context(
        &self,
        session: SessionId,
        context: Option<String>,
    ) -> Result<(), AppError> {
        let Some(mut context) = context else {
            return Ok(());
        };
        context
            .retain(|character| !character.is_control() || matches!(character, '\n' | '\r' | '\t'));
        context.truncate(context.floor_char_boundary(context.len().min(16 * 1024)));
        if context.trim().is_empty() {
            return Ok(());
        }
        let command = RequestId::new();
        let delivery = format!(
            "session-start-context:{}:{}",
            session.get(),
            uuid::Uuid::new_v4()
        );
        let payload = serde_json::json!({"text": context, "wake": false});
        persist(|| {
            self.kernel()
                .executor
                .deliver(command, session, delivery.clone(), payload.clone())
        })
        .await
        .map_err(kernel_error)?;
        Ok(())
    }

    async fn end_session_plugins(&self, id: i64, reason: agena_plugin_host::SessionEndReason) {
        self.mcp_app_views.end_session(id);
        if let Ok(session) = session_id(id) {
            self.claude_channels.stop_session(session);
            self.model_switches.lock().remove(&session);
            self.plugin_session_starts.lock().remove(&session);
            self.config_hook_sessions.lock().remove(&session);
        }
        self.imported_file_watches.end_session(id);
        if let Ok(session) = session_id(id)
            && let Ok(state) = self.state_for_session(session).await
        {
            state
                .executor
                .plugin_manager()
                .broadcast_session_end(agena_plugin_host::SessionEndInput {
                    session_id: id,
                    reason,
                })
                .await;
            state.executor.release_session_mcp(id).await;
        }
        self.imported_shells.end_session(id);
    }
    pub async fn rename_session(&self, id: i64, title: String) -> Result<Session, AppError> {
        self.kernel()
            .sessions
            .update_metadata(
                RequestId::new(),
                session_id(id)?,
                MetadataChange {
                    title: Some(title),
                    ..Default::default()
                },
            )
            .await
            .map_err(kernel_error)?;
        self.get_session(id).await
    }

    /// Refuse a switch the conversation provably cannot fit.
    ///
    /// Every other difference between routes degrades gracefully — history
    /// keeps its text and loses only what the new route cannot deliver. Size is
    /// the one condition that cannot be repaired silently: a model with a
    /// smaller prompt window would reject the request itself. Switching is
    /// therefore blocked with an actionable [`AppError::PromptBudgetExceeded`]
    /// until the conversation is compacted. Sending a message is *not* gated:
    /// the run loop still compacts automatically there, so a session that is
    /// already on the selected model is left alone.
    pub(super) async fn ensure_model_fits_session(
        &self,
        id: i64,
        model: &ModelRef,
    ) -> Result<(), AppError> {
        let state = self.state_for_session(session_id(id)?).await?;
        let selection = self
            .kernel()
            .reader
            .metadata(session_id(id)?)
            .await
            .map_err(kernel_error)?
            .selection
            .clone()
            .unwrap_or_default();
        let current_model = state
            .providers
            .resolve_default_model_selection(&selection)
            .map_err(|error| AppError::Config(error.to_string()))?;
        if current_model.as_ref() == Some(model) {
            return Ok(());
        }
        let metadata = state.providers.model_metadata(model).unwrap_or_default();
        let output = crate::session_output_token_budget(
            metadata.limits.context_window_tokens,
            metadata.limits.max_output_tokens,
            None,
        );
        let Some(limit) = crate::prompt_token_budget(
            metadata.limits.context_window_tokens,
            metadata.limits.max_input_tokens,
            Some(output),
        ) else {
            return Ok(());
        };
        let latest = self
            .kernel()
            .reader
            .latest_usage_round(session_id(id)?)
            .await
            .map_err(kernel_error)?;
        let current = latest
            .as_ref()
            .and_then(|round| round.provider_state.as_ref())
            .and_then(|value| {
                serde_json::from_value::<super::super::kernel::KernelProviderState>(value.clone())
                    .ok()
            })
            .and_then(|state| state.usage)
            .map(|usage| context_usage::context_tokens(&usage));
        let Some(current) = current else {
            return Ok(());
        };
        if current > u64::from(limit) {
            return Err(AppError::PromptBudgetExceeded {
                session_id: id,
                estimated_tokens: current,
                limit_tokens: u64::from(limit),
            });
        }
        Ok(())
    }
    pub async fn set_session_permission(
        &self,
        id: i64,
        permission: agena_domain::PermissionConfig,
    ) -> Result<(), AppError> {
        self.update_session_permission(id, Some(permission), None)
            .await
    }

    pub async fn set_session_permission_profile(
        &self,
        id: i64,
        profile: Option<String>,
    ) -> Result<(), AppError> {
        self.update_session_permission(id, None, profile).await
    }

    async fn update_session_permission(
        &self,
        id: i64,
        permission: Option<agena_domain::PermissionConfig>,
        profile: Option<String>,
    ) -> Result<(), AppError> {
        let session = session_id(id)?;
        let metadata = self
            .kernel()
            .reader
            .metadata(session)
            .await
            .map_err(kernel_error)?;
        let saved = self
            .kernel()
            .reader
            .configuration(session)
            .await
            .map_err(kernel_error)?;
        let mut configuration = (*saved).clone();
        if let Some(custom) = &permission {
            configuration.permission = custom.clone();
        }
        configuration.permission_profile.clone_from(&profile);
        let state = if metadata.workspace_id.is_some() {
            self.state.load_full()
        } else {
            self.global_state.load_full()
        };
        if let Some(id) = profile.as_deref() {
            state
                .config
                .access_control
                .standalone_permission(id)
                .map_err(AppError::Config)?;
        }
        self.validate_session_permission_configuration_with_state(
            metadata.workspace_id,
            &configuration,
            &state,
        )
        .await?;
        self.kernel()
            .sessions
            .configure(
                RequestId::new(),
                session,
                SessionConfigurationChange {
                    permission,
                    permission_profile: Some(profile),
                    ..Default::default()
                },
            )
            .await
            .map_err(kernel_error)?;
        if self.is_acp_scope() {
            self.sync_persisted_acp_session_permissions(session).await;
        }
        Ok(())
    }
    pub async fn fork_session(
        &self,
        request: crate::SessionForkRequest,
    ) -> Result<Session, AppError> {
        self.require_bot_branch_allowed(request.session_id).await?;
        let session = session_id(request.session_id)?;
        self.validate_existing_session_permissions(session).await?;
        self.check_version(session, request.expected_version)
            .await?;
        let through = match request.at_message_id {
            Some(id) => entry_id(id)?,
            None => {
                self.kernel()
                    .reader
                    .history(session, None, 1)
                    .await
                    .map_err(kernel_error)?
                    .entries
                    .first()
                    .ok_or_else(|| AppError::Config("cannot fork an empty session".into()))?
                    .id
            }
        };
        let commands = &self.kernel().sessions;
        let fork = match request.conversation_mode {
            Some(mode) => {
                commands
                    .fork_conversation(RequestId::new(), session, through, mode)
                    .await
            }
            None => commands.fork(RequestId::new(), session, through).await,
        }
        .map_err(kernel_error)?
        .value;
        if let Some(title) = request.title {
            self.kernel()
                .sessions
                .update_metadata(
                    RequestId::new(),
                    fork.id,
                    MetadataChange {
                        title: Some(title),
                        ..Default::default()
                    },
                )
                .await
                .map_err(kernel_error)?;
        }
        self.start_session_plugins(fork.id, SessionStartSource::Fork)
            .await?;
        self.get_session(fork.id.get()).await
    }
    pub async fn rewind_session(
        &self,
        request: crate::SessionRewindRequest,
    ) -> Result<(Session, ComposerDocument), AppError> {
        self.require_writable_bot_history(request.session_id)
            .await?;
        if request.mode == crate::RewindMode::Fork {
            self.require_bot_branch_allowed(request.session_id).await?;
        }
        let session = session_id(request.session_id)?;
        self.check_version(session, request.expected_version)
            .await?;
        let message = entry_id(request.at_message_id)?;
        if request.restore_files {
            self.restore_session_checkpoint(session, request.at_message_id)
                .await?;
        }
        let result = match request.mode {
            // An in-place truncate edits this session's own history. Settle any
            // in-flight run first so a provider stream cannot append past the
            // truncation cut. Settling uses bounded reads and never fences the
            // queue: truncation edits history, it is not a stop, and the same
            // session must remain usable afterwards.
            crate::RewindMode::InPlace => {
                let dispatch = self.session_dispatch(session);
                let _submission = dispatch.submission.lock().await;
                self.stop_cordis_workflows(session).await;
                let mut after = None;
                loop {
                    let page = self
                        .kernel()
                        .reader
                        .active_executions(session, after, 128)
                        .await
                        .map_err(kernel_error)?;
                    for execution in &page.executions {
                        if execution.phase.is_terminal() {
                            continue;
                        }
                        self.cancel_execution_with_outcome(request.session_id, execution.id)
                            .await?;
                    }
                    if !page.has_more {
                        break;
                    }
                    after = page.next;
                }
                self.kernel()
                    .sessions
                    .truncate(RequestId::new(), session, message)
                    .await
            }
            crate::RewindMode::Fork => {
                self.validate_existing_session_permissions(session).await?;
                self.kernel()
                    .sessions
                    .rewind(RequestId::new(), session, message)
                    .await
            }
        }
        .map_err(kernel_error)?
        .value;
        if request.mode == crate::RewindMode::Fork {
            self.start_session_plugins(result.session.id, SessionStartSource::Fork)
                .await?;
        }
        Ok((
            self.get_session(result.session.id.get()).await?,
            result.document,
        ))
    }
    /// Start this conversation over without deleting its stored history.
    ///
    /// Both modes settle any in-flight run first, so a provider stream cannot
    /// append past the new boundary. `History` also retires the transcript the
    /// client shows; `Context` keeps it readable and only clears the prompt.
    pub async fn clear_session(
        &self,
        id: i64,
        mode: crate::SessionClearMode,
    ) -> Result<Session, AppError> {
        let ownership = self.control_tasks.token();
        if self.shutdown.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        let manager = self.clone();
        tokio::spawn(async move {
            let _ownership = ownership;
            manager.clear_session_inner(id, mode).await
        })
        .await
        .map_err(|error| AppError::internal_error(&error))?
    }

    async fn clear_session_inner(
        &self,
        id: i64,
        mode: crate::SessionClearMode,
    ) -> Result<Session, AppError> {
        self.require_writable_bot_history(id).await?;
        let session = session_id(id)?;
        let dispatch = self.session_dispatch(session);
        let submission = dispatch.submission.lock().await;
        let was_paused = read_with_busy_retry(session, "clear_session_configuration", || {
            self.kernel().reader.configuration(session)
        })
        .await?
        .message_queue_paused;
        let cleared = async {
            self.cancel_session_tree_inner(id, false, true).await?;
            let command = RequestId::new();
            persist(|| self.kernel().sessions.clear(command, session, mode.into()))
                .await
                .map_err(kernel_error)
        }
        .await;
        // The temporary queue fence belongs to this operation. A clear must
        // leave the session ready to accept its next user message.
        let resumed = if was_paused {
            Ok(())
        } else {
            self.persist_message_queue_pause(session, false).await
        };
        cleared?;
        resumed?;
        drop(submission);
        self.end_session_plugins(id, agena_plugin_host::SessionEndReason::Clear)
            .await;
        self.start_session_plugins(session, agena_plugin_host::SessionStartSource::Clear)
            .await?;
        self.schedule_memory(session, None);
        self.get_session(id).await
    }
    pub async fn delete_session(&self, id: i64) -> Result<(), AppError> {
        self.delete_session_supervised(id, true).await
    }

    async fn delete_session_supervised(
        &self,
        id: i64,
        cancel_descendants: bool,
    ) -> Result<(), AppError> {
        let ownership = self.control_tasks.token();
        if self.shutdown.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        let manager = self.clone();
        tokio::spawn(async move {
            let _ownership = ownership;
            manager.delete_session_inner(id, cancel_descendants).await
        })
        .await
        .map_err(|error| AppError::internal_error(&error))?
    }

    async fn delete_session_inner(
        &self,
        id: i64,
        cancel_descendants: bool,
    ) -> Result<(), AppError> {
        let session = session_id(id)?;
        let dispatch = self.session_dispatch(session);
        let _disposal = dispatch.disposal.lock().await;
        let configuration = self
            .kernel()
            .reader
            .configuration(session)
            .await
            .map_err(kernel_error)?;
        let is_agent = configuration.relation_kind.is_subagent();
        if cancel_descendants || is_agent {
            self.cancel_active_execution_with_outcome(id).await?;
        }
        let _preparation = if is_agent {
            Some(self.agent_preparation.lock().await)
        } else {
            None
        };
        let _submission = dispatch.submission.lock().await;
        if cancel_descendants || is_agent {
            if self.is_run_active(id).await {
                return Err(AppError::ExecutionAlreadyActive(id));
            }
        } else {
            self.cancel_owned_session(session, false).await?;
        }
        if configuration.worktree.is_some() {
            self.release_worktree(session).await?;
        }
        self.end_session_plugins(id, agena_plugin_host::SessionEndReason::UserExit)
            .await;
        let command = RequestId::new();
        persist(|| self.kernel().sessions.delete(command, session))
            .await
            .map_err(kernel_error)?;
        self.stop_session_lsp(id).await;
        Ok(())
    }
    pub async fn withdraw_user_message(&self, id: i64, message: i64) -> Result<Session, AppError> {
        self.require_writable_bot_history(id).await?;
        self.kernel()
            .sessions
            .withdraw(RequestId::new(), session_id(id)?, entry_id(message)?)
            .await
            .map_err(kernel_error)?;
        self.get_session(id).await
    }
    async fn check_version(
        &self,
        session: SessionId,
        expected: Option<i64>,
    ) -> Result<(), AppError> {
        if let Some(expected) = expected {
            let metadata = self
                .kernel()
                .reader
                .metadata(session)
                .await
                .map_err(kernel_error)?;
            if expected != metadata.metadata_version.get() {
                return Err(AppError::Conflict {
                    session_id: session.get(),
                    expected,
                    current: metadata.metadata_version.get(),
                });
            }
        }
        Ok(())
    }
    pub async fn active_execution(&self, id: i64) -> Option<agena_domain::ExecutionLifecycle> {
        self.kernel()
            .reader
            .control_snapshot(session_id(id).ok()?, 128)
            .await
            .ok()?
            .active_execution
            .clone()
    }
    pub async fn is_run_active(&self, id: i64) -> bool {
        self.active_execution(id).await.is_some()
    }
    pub async fn cancel_active_execution_with_outcome(
        &self,
        id: i64,
    ) -> Result<CancellationOutcome, AppError> {
        self.cancel_session_tree(id, false).await
    }

    pub async fn set_message_queue_paused(&self, id: i64, paused: bool) -> Result<(), AppError> {
        if !paused {
            self.require_writable_bot_history(id).await?;
        }
        let session = session_id(id)?;
        let dispatch = self.session_dispatch(session);
        let _submission = dispatch.submission.lock().await;
        self.persist_message_queue_pause(session, paused).await?;
        if !paused {
            self.restore_queued_executions(session).await?;
        }
        Ok(())
    }

    pub(super) async fn persist_message_queue_pause(
        &self,
        session: SessionId,
        paused: bool,
    ) -> Result<(), AppError> {
        let request = RequestId::new();
        persist(|| {
            self.kernel().sessions.configure(
                request,
                session,
                SessionConfigurationChange {
                    message_queue_paused: Some(paused),
                    ..Default::default()
                },
            )
        })
        .await
        .map_err(kernel_error)?;
        Ok(())
    }

    /// Stop retains pending input until explicit resume. With no pending
    /// input there is nothing to retain: do not strand the next user send
    /// behind an invisible pause. A pre-existing manual pause still wins.
    async fn resume_empty_queue_after_stop(
        &self,
        session: SessionId,
        was_paused: bool,
    ) -> Result<(), AppError> {
        if !was_paused {
            let summary = self
                .kernel()
                .reader
                .summary(session)
                .await
                .map_err(kernel_error)?;
            if summary.queued_executions == 0 {
                self.persist_message_queue_pause(session, false).await?;
            }
        }
        Ok(())
    }

    async fn cancel_session_tree(
        &self,
        id: i64,
        preserve_queue: bool,
    ) -> Result<CancellationOutcome, AppError> {
        self.cancel_session_tree_inner(id, preserve_queue, false)
            .await
    }

    /// The caller holds this session's submission lock while fencing claims.
    async fn cancel_owned_session(
        &self,
        session: SessionId,
        preserve_queue: bool,
    ) -> Result<bool, AppError> {
        let was_paused = self
            .kernel()
            .reader
            .configuration(session)
            .await
            .map_err(kernel_error)?
            .message_queue_paused;
        self.persist_message_queue_pause(session, true).await?;
        let mut found = self.stop_cordis_workflows(session).await;
        let mut after = None;
        loop {
            let page = self
                .kernel()
                .reader
                .active_executions(session, after, 128)
                .await
                .map_err(kernel_error)?;
            for execution in &page.executions {
                found = true;
                if preserve_queue && execution.phase == ExecutionPhase::Queued {
                    continue;
                }
                self.cancel_execution_with_outcome(session.get(), execution.id)
                    .await?;
            }
            if !page.has_more {
                break;
            }
            after = page.next;
        }
        if preserve_queue {
            self.resume_empty_queue_after_stop(session, was_paused).await?;
        }
        if let Some(monitors) = self.tool_executor().monitor_registry() {
            monitors.stop_session(session.get());
        }
        Ok(found)
    }

    /// The channel recovery caller holds the root submission lock until its
    /// authority CAS is complete. Descendants still take their own locks.
    pub(super) async fn cancel_channel_tree_with_locked_root(
        &self,
        id: i64,
    ) -> Result<CancellationOutcome, AppError> {
        self.cancel_session_tree_inner(id, false, true).await
    }

    async fn cancel_session_tree_inner(
        &self,
        id: i64,
        preserve_queue: bool,
        root_submission_held: bool,
    ) -> Result<CancellationOutcome, AppError> {
        let root = session_id(id)?;
        let mut sessions = std::collections::VecDeque::from([root]);
        let mut visited = std::collections::BTreeSet::new();
        let mut found = false;
        while let Some(session) = sessions.pop_front() {
            if !visited.insert(session) {
                continue;
            }
            if visited.len() > 10_000 {
                return Err(AppError::Config(
                    "cancellation task tree exceeds its bound".into(),
                ));
            }
            // Fence all future claims before signalling a running task. Its
            // completion/cancellation can otherwise release the next input.
            let dispatch = self.session_dispatch(session);
            let _submission = if root_submission_held && session == root {
                None
            } else {
                Some(dispatch.submission.lock().await)
            };
            found |= self.cancel_owned_session(session, preserve_queue).await?;
            let mut before = None;
            loop {
                let page = self
                    .kernel()
                    .reader
                    .query_summaries(SummaryQuery {
                        parent_id: Some(session),
                        include_global: true,
                        before,
                        limit: 200,
                        ..Default::default()
                    })
                    .await
                    .map_err(kernel_error)?;
                sessions.extend(
                    page.sessions
                        .iter()
                        .filter(|s| s.relation_kind.is_subagent())
                        .map(|s| s.id),
                );
                if !page.has_more {
                    break;
                }
                before = page.next;
            }
        }
        Ok(if found {
            CancellationResult::CancellationRequested
        } else {
            CancellationResult::NotFound
        }
        .into())
    }

    pub async fn cancel_execution_with_outcome(
        &self,
        id: i64,
        execution: ExecutionId,
    ) -> Result<CancellationOutcome, AppError> {
        let session = session_id(id)?;
        let before = match self.kernel().reader.execution(session, execution).await {
            Ok(view) => view,
            Err(KernelError::NotFound(_)) => return Ok(CancellationResult::NotFound.into()),
            Err(error) => return Err(kernel_error(error)),
        };
        if before.phase.is_terminal() {
            return Ok(CancellationResult::AlreadyTerminal.into());
        }
        let _registration = AttemptControlRegistration::new(
            self.attempt_controls.clone(),
            (id, execution, before.generation),
        );
        // Signal external cancellation promptly; the returned acknowledgement
        // still waits for the durable cancellation fence below.
        if let Some(run) = self
            .active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&execution)
        {
            run.phase(agena_domain::ExecutionPhase::Cancelling);
            run.cancel.cancel();
        }
        let request = RequestId::new();
        persist(|| {
            self.kernel()
                .sessions
                .cancel_owned(request, session, execution)
        })
        .await
        .map_err(kernel_error)?;
        self.tool_executor()
            .plugin_manager()
            .dispatch_agent_cancel(agena_plugin_host::AgentCancelInput {
                session_id: id,
                execution_id: execution.to_string(),
            })
            .await;
        Ok(CancellationResult::CancellationRequested.into())
    }
    /// Commit a generation-checked fence before signalling external effects.
    /// The accepted cancellation owns its handoff even if the HTTP waiter goes
    /// away while the kernel is committing the command.
    pub async fn cancel_execution_attempt_with_outcome(
        &self,
        id: i64,
        execution: ExecutionId,
        generation: AttemptGeneration,
    ) -> Result<CancellationOutcome, AppError> {
        // Acquire ownership before checking admission so shutdown either sees
        // this task or this task rejects without effects.
        let ownership = self.control_tasks.token();
        if self.shutdown.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        let registration = AttemptControlRegistration::new(
            self.attempt_controls.clone(),
            (id, execution, generation),
        );
        let manager = self.clone();
        let (sent, received) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let _ownership = ownership;
            let _registration = registration;
            let result = manager
                .cancel_execution_attempt_inner(id, execution, generation)
                .await;
            let _ = sent.send(result);
        });
        received.await.map_err(|_| AppError::Cancelled)?
    }

    async fn cancel_execution_attempt_inner(
        &self,
        id: i64,
        execution: ExecutionId,
        generation: AttemptGeneration,
    ) -> Result<CancellationOutcome, AppError> {
        let session = session_id(id)?;
        let dispatch = self.session_dispatch(session);
        let _submission = dispatch.submission.lock().await;
        let before = match self
            .kernel()
            .reader
            .execution_attempt(session, execution, generation)
            .await
        {
            Ok(attempt) => attempt,
            Err(KernelError::NotFound(_) | KernelError::Ownership) => {
                return Ok(CancellationResult::NotFound.into());
            }
            Err(error) => return Err(kernel_error(error)),
        };
        if before.current_generation != generation {
            return Ok(CancellationResult::ExecutionMismatch.into());
        }
        if before.phase.is_terminal() {
            return Ok(CancellationResult::AlreadyTerminal.into());
        }
        let request = RequestId::new();
        // The read above is only a no-op fast path. This writer check is the
        // authority against a retry/claim race, including other kernel callers.
        match persist(|| {
            self.kernel()
                .sessions
                .cancel_attempt(request, session, execution, generation)
        })
        .await
        {
            Ok(_) => {}
            Err(KernelError::StaleAttempt) => {
                return Ok(CancellationResult::ExecutionMismatch.into());
            }
            Err(KernelError::Conflict(_)) => return Ok(CancellationResult::AlreadyTerminal.into()),
            Err(KernelError::NotFound(_) | KernelError::Ownership) => {
                return Ok(CancellationResult::NotFound.into());
            }
            Err(error) => return Err(kernel_error(error)),
        }
        if let Some(run) = self
            .active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&execution)
            .filter(|run| run.session == session && run.generation == generation)
        {
            run.phase(agena_domain::ExecutionPhase::Cancelling);
            run.cancel.cancel();
        }
        self.tool_executor()
            .plugin_manager()
            .dispatch_agent_cancel(agena_plugin_host::AgentCancelInput {
                session_id: id,
                execution_id: execution.to_string(),
            })
            .await;
        Ok(CancellationResult::CancellationRequested.into())
    }

    pub async fn steer_input(&self, id: i64, document: ComposerDocument) -> Result<(), AppError> {
        let session = session_id(id)?;
        if self.external_agent(session).await?.is_some() {
            self.require_writable_bot_history(id).await?;
            if document
                .0
                .iter()
                .any(|node| !matches!(node, agena_domain::ComposerNode::Text { .. }))
            {
                return Err(AppError::Config(
                    "Additional ACP instructions use text.".into(),
                ));
            }
            return self.steer_external_agent(session, document.text()).await;
        }
        // Steering is a committed input execution queued behind the current
        // owner. It has a stable identity and cannot mutate frozen input.
        let session = self.get_session(id).await?;
        let options = self
            .options_for_session(session_id(session.id)?, &session.execution.selection)
            .await?;
        let mut request = crate::SessionUserRunRequest::new(id, options, document);
        request.wait_for_turn = true;
        self.submit(request).await?;
        Ok(())
    }
    pub async fn reply_permission(
        &self,
        request: crate::SessionPermissionReplyRequest,
    ) -> Result<(), AppError> {
        let id = request.request.session_id;
        self.require_writable_bot_history(id).await?;
        let session = session_id(id)?;
        let reply = request.request.reply;
        let interaction = InteractionId::try_from(
            reply
                .request_id
                .parse::<i64>()
                .map_err(|e| AppError::Config(e.to_string()))?,
        )
        .map_err(|e| AppError::Config(e.to_string()))?;
        let allow = match reply.kind {
            PermissionReplyKind::AllowOnce | PermissionReplyKind::AllowAlways => true,
            PermissionReplyKind::DenyOnce | PermissionReplyKind::DenyAlways => false,
            PermissionReplyKind::AutoApprove => {
                let view = persist(|| self.kernel().reader.interaction(session, interaction))
                    .await
                    .map_err(|error| interaction_error(error, "permission", interaction))?;
                if let Some(decision) = &view.decision {
                    return match decision {
                        InteractionDecision::Permission { reply: stored, .. }
                            if stored == &reply =>
                        {
                            Ok(())
                        }
                        _ => Err(interaction_not_pending("permission", interaction)),
                    };
                }
                let InteractionRequest::Permission { action_key, .. } = &view.request else {
                    return Err(AppError::Config("this is not a permission request".into()));
                };
                let action = serde_json::from_str(action_key)?;
                let state = self.state_for_session(session).await?;
                let context = self.execution_context_with_state(session, &state).await?;
                let executor = state.executor.for_session_context_async(&context).await;
                self.classify_permission(
                    &action,
                    &agena_domain::PermissionDecision::Auto {
                        reason: "user requested automatic review".into(),
                    },
                    session,
                    &state,
                    &executor,
                )
                .await
                .ok_or_else(|| {
                    AppError::Config("automatic approval could not decide this request".into())
                })?
            }
        };
        let remember = match reply.kind {
            PermissionReplyKind::AllowAlways | PermissionReplyKind::DenyAlways => {
                Some(RememberPermission {
                    mode: if allow {
                        PermissionMode::Allow
                    } else {
                        PermissionMode::Deny
                    },
                    scope: reply.scope.unwrap_or(PermissionScope::Session),
                })
            }
            _ => None,
        };
        let persistent_acp_rule = if let (Some(_source), Some(remember)) =
            (&self.acp_workspace_source, remember.as_ref())
            && matches!(
                remember.scope,
                PermissionScope::Workspace | PermissionScope::Global
            ) {
            let action_key = persist(|| self.kernel().reader.interaction(session, interaction))
                .await
                .ok()
                .and_then(|view| match &view.request {
                    InteractionRequest::Permission { action_key, .. } => Some(action_key.clone()),
                    _ => None,
                });
            let workspace_id = if remember.scope == PermissionScope::Workspace {
                persist(|| self.kernel().reader.metadata(session))
                    .await
                    .ok()
                    .and_then(|meta| meta.workspace_id)
            } else {
                None
            };
            action_key.map(|action_key| (action_key, remember.clone(), workspace_id))
        } else {
            None
        };
        let reply_reason = reply.reason.clone();
        let operator = request.operator.clone();
        let command = RequestId::new();
        let decision = InteractionDecision::Permission {
            reply,
            allowed: allow,
        };
        let result = persist(|| {
            self.kernel().sessions.reply(
                command,
                session,
                interaction,
                decision.clone(),
                remember.clone(),
            )
        })
        .await;
        if let Err(error) = result {
            // Concurrent automatic reviews can finish with different model
            // verdicts. The complete user reply identifies its durable winner;
            // a replay must reuse that verdict rather than replace it.
            if matches!(error, KernelError::Conflict(_))
                && matches!(
                    &decision,
                    InteractionDecision::Permission { reply, .. }
                        if reply.kind == PermissionReplyKind::AutoApprove
                )
            {
                let stored = persist(|| self.kernel().reader.interaction(session, interaction))
                    .await
                    .map_err(|error| interaction_error(error, "permission", interaction))?;
                if matches!(
                    (&stored.decision, &decision),
                    (
                        Some(InteractionDecision::Permission { reply: winner, .. }),
                        InteractionDecision::Permission { reply, .. }
                    ) if winner == reply
                ) {
                    return Ok(());
                }
            }
            return Err(interaction_error(error, "permission", interaction));
        }
        if let (Some(source), Some((action_key, remember, workspace_id))) =
            (&self.acp_workspace_source, persistent_acp_rule)
        {
            let persisted = agena_storage::PersistedPermissionRule {
                id: None,
                created_at_ms: None,
                updated_at_ms: None,
                action_key: action_key.clone(),
                mode: remember.mode,
                scope: remember.scope,
                session_id: None,
                workspace_id,
                source: "interaction".to_owned(),
                reason: reply_reason,
                operator,
                revoked_at_ms: None,
                revoked_reason: None,
                revoked_by: None,
            };
            if let Err(error) = source.permissions.upsert(&persisted).await {
                tracing::warn!(
                    session_id = id,
                    scope = ?remember.scope,
                    %error,
                    "failed to persist ACP remembered workspace/global permission rule"
                );
            } else if let Ok(local_rules) = self
                .kernel_runtime
                .permissions
                .resolve(&action_key, None, workspace_id)
                .await
            {
                for rule in local_rules {
                    if rule.scope == remember.scope
                        && rule.workspace_id == workspace_id
                        && let Some(rule_id) = rule.id
                    {
                        let _ = self.kernel_runtime.permissions.delete(rule_id).await;
                    }
                }
            }
        } else if self.is_acp_scope()
            && remember
                .as_ref()
                .is_some_and(|rule| rule.scope == PermissionScope::Session)
        {
            self.sync_persisted_acp_session_permissions(session).await;
        }
        // The committed decision is the acknowledgement. Its execution owner
        // can now advance independently; a later read is not part of deciding
        // whether this reply succeeded.
        Ok(())
    }
    pub async fn reply_user_input(
        &self,
        request: crate::SessionExecutionReplyRequest<agena_domain::UserInputReply>,
    ) -> Result<(), AppError> {
        self.require_writable_bot_history(request.session_id)
            .await?;
        let session = session_id(request.session_id)?;
        let reply = request.reply;
        if let Some(id) = super::external_agent::input_requests::input_id(&reply.request_id) {
            return self.reply_external_agent_input(session, id, reply).await;
        }
        let interaction = InteractionId::try_from(
            reply
                .request_id
                .parse::<i64>()
                .map_err(|e| AppError::Config(e.to_string()))?,
        )
        .map_err(|e| AppError::Config(e.to_string()))?;
        let view = self
            .kernel()
            .reader
            .interaction(session, interaction)
            .await
            .map_err(|error| interaction_error(error, "user input", interaction))?;
        let InteractionRequest::Input { request: input } = &view.request else {
            return Err(AppError::Config("this is not a user input request".into()));
        };
        validate_answers(input, &reply)?;
        let form_tool = (input.kind.as_str() == super::external_agent::FORM_INPUT_KIND
            && reply.kind == UserInputReplyKind::Submit)
            .then_some(view.tool_id);
        drop(view);
        if let Some(tool) = form_tool {
            self.validate_external_agent_form_reply(session, tool, &reply.answers)
                .await?;
        }
        let decision = match reply.kind {
            UserInputReplyKind::Submit | UserInputReplyKind::Timeout => {
                InteractionDecision::Input(serde_json::to_string(&reply)?)
            }
            UserInputReplyKind::Cancel => InteractionDecision::Cancel,
        };
        self.kernel()
            .sessions
            .reply(RequestId::new(), session, interaction, decision, None)
            .await
            .map_err(|error| interaction_error(error, "user input", interaction))?;
        Ok(())
    }
    pub async fn mark_interactive_request_presented(
        &self,
        id: i64,
        request: String,
    ) -> Result<(), AppError> {
        if let Some(input) = super::external_agent::input_requests::input_id(&request) {
            return self
                .present_external_agent_input(session_id(id)?, input)
                .await;
        }
        let interaction = InteractionId::try_from(
            request
                .parse::<i64>()
                .map_err(|e| AppError::Config(e.to_string()))?,
        )
        .map_err(|e| AppError::Config(e.to_string()))?;
        self.kernel()
            .sessions
            .present_interaction(RequestId::new(), session_id(id)?, interaction)
            .await
            .map_err(|error| interaction_error(error, "interactive", interaction))?;
        Ok(())
    }
}
fn interaction_not_pending(kind: &str, interaction: InteractionId) -> AppError {
    AppError::InteractiveRequestNotPending {
        request_kind: kind.into(),
        request_id: interaction.get().to_string(),
    }
}
fn interaction_error(error: KernelError, kind: &str, interaction: InteractionId) -> AppError {
    match error {
        KernelError::NotFound(_) | KernelError::Ownership | KernelError::Conflict(_) => {
            interaction_not_pending(kind, interaction)
        }
        other => kernel_error(other),
    }
}
fn command_error(error: AppError) -> SessionExecutionCommandError {
    SessionExecutionCommandError::from_failure(error.failure())
}
#[async_trait::async_trait]
impl SessionExecutionCommandService for SessionManager {
    async fn session_setup(
        &self,
        input: agena_plugin_host::sdk::ImportedSessionSetupInput,
    ) -> Result<(), SessionExecutionCommandError> {
        let session = session_id(input.session_id).map_err(command_error)?;
        let state = self
            .state_for_session(session)
            .await
            .map_err(command_error)?;
        let plugins = state.executor.plugin_manager();
        if !plugins.has_subscription(agena_plugin_host::HookSubscription::IMPORTED_SESSION_SETUP) {
            return Ok(());
        }
        let context = self
            .execution_context_with_state(session, &state)
            .await
            .map_err(command_error)?;
        let executor = state.executor.for_session_resource_context(&context);
        if !executor.is_global() {
            plugins
                .dispatch_imported_session_setup(input, |key| executor.plugin_is_enabled(key))
                .await;
        }
        Ok(())
    }

    async fn provision_session_worktree(
        &self,
        session: i64,
        request: agena_domain::SessionWorktreeRequest,
    ) -> Result<(), SessionExecutionCommandError> {
        let session_id = session_id(session).map_err(command_error)?;
        let state = self
            .state_for_session(session_id)
            .await
            .map_err(command_error)?;
        self.provision_worktree(session_id, &state, request)
            .await
            .map_err(command_error)?;
        let metadata = self
            .kernel()
            .reader
            .metadata(session_id)
            .await
            .map_err(|error| command_error(kernel_error(error)))?;
        let configuration = self
            .kernel()
            .reader
            .configuration(session_id)
            .await
            .map_err(|error| command_error(kernel_error(error)))?;
        self.validate_session_permission_configuration_with_state(
            metadata.workspace_id,
            &configuration,
            &state,
        )
        .await
        .map_err(command_error)?;
        Ok(())
    }

    async fn session_started(
        &self,
        id: i64,
        source: agena_plugin_host::SessionStartSource,
    ) -> Result<(), SessionExecutionCommandError> {
        let session = session_id(id).map_err(command_error)?;
        self.start_session_plugins(session, source)
            .await
            .map_err(command_error)
    }

    async fn clear_runtime_session(
        &self,
        session: i64,
        mode: crate::SessionClearMode,
    ) -> Result<bool, SessionExecutionCommandError> {
        self.clear_session(session, mode).await.map_err(command_error)?;
        Ok(true)
    }

    async fn delete_runtime_session(&self, session: i64) -> Result<bool, SessionExecutionCommandError> {
        self.delete_session_supervised(session, false).await.map_err(command_error)?;
        Ok(true)
    }

    async fn session_ended(&self, session: i64, reason: agena_plugin_host::SessionEndReason) {
        self.end_session_plugins(session, reason).await;
    }

    async fn list_claude_channels(
        &self,
        session: i64,
    ) -> Result<Vec<agena_domain::claude_channels::ClaudeChannelView>, SessionExecutionCommandError> {
        self.claude_channel_views(session).await.map_err(command_error)
    }

    async fn list_declared_claude_channels(
        &self,
        session: i64,
    ) -> Result<Vec<agena_domain::claude_channels::ClaudeChannelDefinition>, SessionExecutionCommandError> {
        self.claude_channel_catalog(session).await.map_err(command_error)
    }

    async fn configure_claude_channel(
        &self,
        session: i64,
        action: agena_domain::claude_channels::ClaudeChannelAction,
    ) -> Result<Vec<agena_domain::claude_channels::ClaudeChannelView>, SessionExecutionCommandError> {
        self.update_claude_channel(session, action).await.map_err(command_error)
    }

    async fn register_working_directory(
        &self,
        session: i64,
        request: agena_domain::RegisterSessionWorkingDirectory,
    ) -> Result<agena_domain::SessionWorkingDirectoryRegistration, SessionExecutionCommandError>
    {
        self.add_session_working_directory(session, request)
            .await
            .map_err(command_error)
    }

    async fn remove_working_directory(
        &self,
        session: i64,
        request: agena_domain::RemoveSessionWorkingDirectory,
    ) -> Result<agena_domain::SessionWorkingDirectoryRemoval, SessionExecutionCommandError> {
        self.remove_session_working_directory(session, request)
            .await
            .map_err(command_error)
    }

    async fn session_team(
        &self,
        session: i64,
    ) -> Result<Option<agena_domain::agent_teams::AgentTeamSnapshot>, SessionExecutionCommandError>
    {
        self.session_team_snapshot(session)
            .await
            .map_err(command_error)
    }

    async fn shutdown_session_team(
        &self,
        session: i64,
        request: agena_domain::agent_teams::AgentTeamShutdownHttpRequest,
    ) -> Result<Option<agena_domain::agent_teams::AgentTeamSnapshot>, SessionExecutionCommandError>
    {
        SessionManager::shutdown_session_team(self, session, request)
            .await
            .map_err(command_error)
    }

    async fn session_team_worktree_diff(
        &self,
        session: i64,
        target: String,
    ) -> Result<agena_domain::agent_teams::AgentTeamWorktreeDiff, SessionExecutionCommandError> {
        SessionManager::session_team_worktree_diff(self, session, &target)
            .await
            .map_err(command_error)
    }

    async fn session_team_worktree_integrate(
        &self,
        session: i64,
        target: String,
        request: agena_domain::agent_teams::AgentTeamWorktreeIntegrateHttpRequest,
    ) -> Result<
        agena_domain::agent_teams::AgentTeamWorktreeIntegrateResult,
        SessionExecutionCommandError,
    > {
        SessionManager::session_team_worktree_integrate(self, session, &target, request)
            .await
            .map_err(command_error)
    }

    async fn session_team_worktree_discard(
        &self,
        session: i64,
        target: String,
        request: agena_domain::agent_teams::AgentTeamWorktreeDiscardHttpRequest,
    ) -> Result<
        agena_domain::agent_teams::AgentTeamWorktreeDiscardResult,
        SessionExecutionCommandError,
    > {
        SessionManager::session_team_worktree_discard(self, session, &target, request)
            .await
            .map_err(command_error)
    }

    async fn list_session_checkpoints(
        &self,
        session: i64,
    ) -> Result<
        agena_domain::session_checkpoints::SessionCheckpointListResponse,
        SessionExecutionCommandError,
    > {
        SessionManager::list_session_checkpoints(self, session)
            .await
            .map_err(command_error)
    }

    async fn session_checkpoint_diff(
        &self,
        session: i64,
        entry_id: i64,
    ) -> Result<
        agena_domain::session_checkpoints::SessionCheckpointDiffResponse,
        SessionExecutionCommandError,
    > {
        SessionManager::session_checkpoint_diff(self, session, entry_id)
            .await
            .map_err(command_error)
    }

    async fn prepare_session_profile(
        &self,
        workspace_id: Option<i64>,
        configuration: SessionConfiguration,
        requested: Option<String>,
        use_default: bool,
    ) -> Result<SessionConfiguration, SessionExecutionCommandError> {
        SessionManager::prepare_session_profile(
            self,
            workspace_id,
            configuration,
            requested,
            use_default,
        )
        .await
        .map_err(command_error)
    }

    async fn list_external_agents(
        &self,
    ) -> Result<Vec<agena_domain::ExternalAgentCatalogEntry>, SessionExecutionCommandError> {
        Ok(self.list_external_agents())
    }

    async fn external_agent_options(
        &self,
        session_id: i64,
        change: Option<agena_domain::ExternalAgentOptionChange>,
        preview: bool,
    ) -> Result<agena_domain::ExternalAgentOptions, SessionExecutionCommandError> {
        self.inspect_external_agent_options(session_id, change, preview)
            .await
            .map_err(command_error)
    }

    async fn external_agent_workspace(
        &self,
        workspace_id: i64,
        action: agena_domain::ExternalAgentWorkspaceAction,
    ) -> Result<agena_domain::ExternalAgentWorkspaceResult, SessionExecutionCommandError> {
        self.manage_external_agent_workspace(workspace_id, action)
            .await
            .map_err(command_error)
    }

    async fn external_agent_session(
        &self,
        session_id: i64,
        action: agena_domain::ExternalAgentSessionAction,
    ) -> Result<agena_domain::ExternalAgentSessionResult, SessionExecutionCommandError> {
        self.manage_external_agent_session(session_id, action)
            .await
            .map_err(command_error)
    }

    async fn external_agent_auth(
        &self,
        session_id: i64,
        action: agena_domain::ExternalAgentAuthAction,
    ) -> Result<agena_domain::ExternalAgentAuth, SessionExecutionCommandError> {
        self.handle_external_agent_auth(session_id, action)
            .await
            .map_err(command_error)
    }

    async fn external_agent_auth_by_agent(
        &self,
        agent: agena_domain::ExternalAgent,
        action: agena_domain::ExternalAgentAuthAction,
    ) -> Result<agena_domain::ExternalAgentAuth, SessionExecutionCommandError> {
        self.handle_external_agent_auth_by_agent(agent, action)
            .await
            .map_err(command_error)
    }

    async fn external_agent_live_auth(
        &self,
        session_id: i64,
    ) -> Result<Option<agena_domain::ExternalAgentAuthStatus>, SessionExecutionCommandError> {
        self.handle_external_agent_live_auth(session_id)
            .await
            .map_err(command_error)
    }

    async fn external_agent_providers(
        &self,
        session_id: i64,
    ) -> Result<agena_domain::ExternalAgentProviders, SessionExecutionCommandError> {
        self.inspect_external_agent_providers(session_id)
            .await
            .map_err(command_error)
    }

    async fn external_agent_providers_by_agent(
        &self,
        agent: agena_domain::ExternalAgent,
    ) -> Result<agena_domain::ExternalAgentProviders, SessionExecutionCommandError> {
        self.inspect_external_agent_providers_by_agent(agent)
            .await
            .map_err(command_error)
    }

    async fn external_agent_work(
        &self,
        session_id: i64,
        cancel_id: Option<uuid::Uuid>,
    ) -> Result<Vec<agena_domain::ExternalAgentWorkItem>, SessionExecutionCommandError> {
        self.handle_external_agent_work(session_id, cancel_id)
            .await
            .map_err(command_error)
    }

    async fn list_bots(
        &self,
        include_archived: bool,
    ) -> Result<agena_assistant::bot::BotList, SessionExecutionCommandError> {
        SessionManager::list_bot_profiles(self, include_archived)
            .await
            .map_err(command_error)
    }
    async fn create_bot(
        &self,
        create: agena_assistant::bot::BotCreate,
    ) -> Result<agena_assistant::bot::BotProfile, SessionExecutionCommandError> {
        SessionManager::create_bot_profile(self, create)
            .await
            .map_err(command_error)
    }
    async fn get_bot(
        &self,
        id: uuid::Uuid,
    ) -> Result<agena_assistant::bot::BotProfile, SessionExecutionCommandError> {
        SessionManager::get_bot_profile(self, id)
            .await
            .map_err(command_error)
    }
    async fn update_bot(
        &self,
        id: uuid::Uuid,
        update: agena_assistant::bot::BotUpdate,
    ) -> Result<agena_assistant::bot::BotProfile, SessionExecutionCommandError> {
        SessionManager::update_bot_profile(self, id, update)
            .await
            .map_err(command_error)
    }
    async fn archive_bot(
        &self,
        id: uuid::Uuid,
        archive: agena_assistant::bot::BotArchive,
    ) -> Result<agena_assistant::bot::BotProfile, SessionExecutionCommandError> {
        SessionManager::archive_bot_profile(self, id, archive)
            .await
            .map_err(command_error)
    }
    async fn ensure_named_bot_session(
        &self,
        id: uuid::Uuid,
    ) -> Result<agena_assistant::bot::BotSession, SessionExecutionCommandError> {
        SessionManager::ensure_named_bot_session(self, id)
            .await
            .map_err(command_error)
    }
    async fn create_bot_conversation(
        &self,
        id: uuid::Uuid,
        title: Option<String>,
    ) -> Result<agena_assistant::bot::BotSession, SessionExecutionCommandError> {
        SessionManager::create_bot_conversation_for(self, id, title)
            .await
            .map_err(command_error)
    }
    async fn ensure_default_bot_profile(
        &self,
    ) -> Result<agena_assistant::bot::BotProfile, SessionExecutionCommandError> {
        SessionManager::ensure_default_bot_profile(self)
            .await
            .map_err(command_error)
    }

    async fn ensure_bot_session(&self) -> Result<i64, SessionExecutionCommandError> {
        SessionManager::ensure_bot_session(self)
            .await
            .map_err(command_error)
    }

    async fn edit_queued_message(
        &self,
        request: crate::SessionQueuedMessageEditRequest,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError> {
        self.require_writable_bot_history(request.session_id)
            .await
            .map_err(command_error)?;
        let session = session_id(request.session_id).map_err(command_error)?;
        let revision = agena_storage::kernel::EntryRevision::try_from(request.expected_revision)
            .map_err(|error| command_error(AppError::Config(error.to_string())))?;
        let dispatch = self.session_dispatch(session);
        let _submission = dispatch.submission.lock().await;
        // Later submissions can select another model. Edit attachments using
        // the route the queued supervisor will actually run, rather than the
        // session's most recently selected model or reloaded provider config.
        let supervised = self
            .active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&request.execution_id)
            .filter(|run| run.session == session)
            .map(|run| (run.model.clone(), run.state.clone()));
        let (model, state) = match supervised {
            Some(value) => value,
            None => {
                let metadata = self
                    .kernel()
                    .reader
                    .metadata(session)
                    .await
                    .map_err(|error| command_error(kernel_error(error)))?;
                let options = self
                    .options_for_session(session, &metadata.selection.clone().unwrap_or_default())
                    .await
                    .map_err(command_error)?;
                (
                    options.model,
                    self.state_for_session(session)
                        .await
                        .map_err(command_error)?,
                )
            }
        };
        let mut document = request.document;
        let (media_target, model_context) = match self.external_agent(session).await.map_err(command_error)? {
            Some(agent) => {
                super::external_agent::validate_document(&document).map_err(command_error)?;
                (super::media::MediaTarget::ExternalAgent(agent), Vec::new())
            }
            None => {
                use super::imported_skills::{
                    has_declared_reference, selected_skill_context, typed_skill_names,
                };
                let typed = typed_skill_names(&document, false);
                let model_context = if !typed.is_empty() || has_declared_reference(&document) {
                    let context = self
                        .execution_context_for_execution(session, &state, Some(request.execution_id))
                        .await
                        .map_err(command_error)?;
                    let executor = state.executor.for_session_resource_context(&context);
                    selected_skill_context(
                        &executor,
                        &mut document,
                        context.owner.is_none() && context.channel_authority.is_none(),
                        &typed,
                    )
                    .await
                    .map_err(command_error)?
                } else {
                    Vec::new()
                };
                (super::media::MediaTarget::Provider(model), model_context)
            }
        };
        let (document, blobs) = self
            .prepare_user_media_with_state(
                session,
                media_target,
                document,
                request.request_id,
                state,
                None,
                None,
            )
            .await
            .map_err(command_error)?;
        persist(|| {
            self.kernel().sessions.edit_queued_user_message(
                request.request_id,
                session,
                request.execution_id,
                revision,
                UserMessageInput {
                    document: document.clone(),
                    author: None,
                    origin: None,
                    model_context: model_context.clone(),
                },
                &blobs,
            )
        })
        .await
        .map_err(|error| {
            command_error(match error {
                KernelError::Conflict(message) => AppError::PersistenceConflict(message),
                other => kernel_error(other),
            })
        })?;
        Ok(SessionExecutionCommandOutcome::completed(
            request.session_id,
        ))
    }

    async fn create_session(
        &self,
        r: SessionCreateRequest,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError> {
        Ok(SessionExecutionCommandOutcome::completed(
            SessionManager::create_session(self, r)
                .await
                .map_err(command_error)?
                .id,
        ))
    }
    async fn submit_user_run(
        &self,
        r: crate::SessionUserRunRequest,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError> {
        self.submit(r).await.map_err(command_error)
    }
    async fn continue_session(
        &self,
        r: SessionExecutionRequest,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError> {
        self.start_continue_session(r).await.map_err(command_error)
    }
    async fn compact_session(
        &self,
        r: SessionExecutionRequest,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError> {
        self.start_compact_session(r).await.map_err(command_error)
    }
    async fn fork_session(
        &self,
        r: crate::SessionForkRequest,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError> {
        Ok(SessionExecutionCommandOutcome::completed(
            SessionManager::fork_session(self, r)
                .await
                .map_err(command_error)?
                .id,
        ))
    }
    async fn rewind_session(
        &self,
        r: crate::SessionRewindRequest,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError> {
        Ok(SessionExecutionCommandOutcome::completed(
            SessionManager::rewind_session(self, r)
                .await
                .map_err(command_error)?
                .0
                .id,
        ))
    }
    async fn import_session_file(
        &self,
        request_id: agena_domain::CommandId,
        path: &std::path::Path,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError> {
        let workspace = self.current_workspace_id().await.map_err(command_error)?;
        let validator = self
            .session_archive_permission_validator(workspace)
            .await
            .map_err(command_error)?;
        // Parsing stays in this future until a self-owned disk staging
        // database exists. Detached writer work never needs the caller's file.
        let imported = persist(|| {
            self.kernel().sessions.import_archive_validated(
                request_id,
                workspace,
                path,
                validator.clone(),
            )
        })
        .await
        .map_err(|error| SessionExecutionCommandError::from_failure(archive_failure(error)))?;
        Ok(SessionExecutionCommandOutcome::completed(
            imported.value.id.get(),
        ))
    }
    async fn steer_input(
        &self,
        id: i64,
        document: ComposerDocument,
    ) -> Result<(), SessionExecutionCommandError> {
        SessionManager::steer_input(self, id, document)
            .await
            .map_err(command_error)
    }
    async fn reply_permission(
        &self,
        r: crate::SessionPermissionReplyRequest,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError> {
        let id = r.request.session_id;
        SessionManager::reply_permission(self, r)
            .await
            .map_err(command_error)?;
        Ok(SessionExecutionCommandOutcome::completed(id))
    }
    async fn reply_user_input(
        &self,
        r: crate::SessionExecutionReplyRequest<agena_domain::UserInputReply>,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError> {
        let id = r.session_id;
        SessionManager::reply_user_input(self, r)
            .await
            .map_err(command_error)?;
        Ok(SessionExecutionCommandOutcome::completed(id))
    }
    async fn mark_interactive_request_presented(
        &self,
        id: i64,
        r: String,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError> {
        SessionManager::mark_interactive_request_presented(self, id, r)
            .await
            .map_err(command_error)?;
        Ok(SessionExecutionCommandOutcome::completed(id))
    }
    async fn clear_session_selection(
        &self,
        id: i64,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError> {
        SessionManager::clear_session_selection(self, id)
            .await
            .map_err(command_error)?;
        Ok(SessionExecutionCommandOutcome::completed(id))
    }
    async fn update_session_selection(
        &self,
        id: i64,
        r: SessionRunOptions,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError> {
        SessionManager::switch_session_selection(self, id, r)
            .await
            .map_err(command_error)?;
        Ok(SessionExecutionCommandOutcome::completed(id))
    }
    async fn change_session_selection(
        &self,
        id: i64,
        options: Option<SessionRunOptions>,
        interaction: agena_domain::ModelSwitchInteraction,
    ) -> Result<crate::SessionModelSwitchOutcome, SessionExecutionCommandError> {
        self.change_model_selection(id, options, interaction)
            .await
            .map_err(command_error)
    }
    async fn set_session_permission(
        &self,
        id: i64,
        r: agena_domain::PermissionConfig,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError> {
        SessionManager::set_session_permission(self, id, r)
            .await
            .map_err(command_error)?;
        Ok(SessionExecutionCommandOutcome::completed(id))
    }
    async fn set_session_permission_profile(
        &self,
        id: i64,
        profile: Option<String>,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError> {
        SessionManager::set_session_permission_profile(self, id, profile)
            .await
            .map_err(command_error)?;
        Ok(SessionExecutionCommandOutcome::completed(id))
    }
    async fn sync_acp_session_state(
        &self,
        session_id: i64,
    ) -> Result<(), SessionExecutionCommandError> {
        if self.is_acp_scope() {
            self.sync_persisted_acp_session_permissions_by_id(session_id)
                .await;
        }
        Ok(())
    }
}
#[async_trait::async_trait]
impl crate::SessionExecutionControl for SessionManager {
    async fn selected_execution_selection(
        &self,
        id: i64,
    ) -> Result<ExecutionSelection, crate::SessionExecutionControlError> {
        self.get_session(id)
            .await
            .map(|session| session.execution.selection)
            .map_err(|error| crate::SessionExecutionControlError::internal_error(&error))
    }

    async fn execution_attempt(
        &self,
        id: i64,
        execution: ExecutionId,
        generation: AttemptGeneration,
    ) -> Result<Option<crate::SessionExecutionAttempt>, crate::SessionExecutionControlError> {
        SessionManager::execution_attempt(self, id, execution, generation)
            .await
            .map_err(|error| crate::SessionExecutionControlError::internal_error(&error))
    }
    async fn set_message_queue_paused(
        &self,
        id: i64,
        paused: bool,
    ) -> Result<(), crate::SessionExecutionControlError> {
        SessionManager::set_message_queue_paused(self, id, paused)
            .await
            .map_err(|e| crate::SessionExecutionControlError::internal_error(&e))
    }
    async fn active_execution(&self, id: i64) -> Option<agena_domain::ExecutionLifecycle> {
        SessionManager::active_execution(self, id).await
    }
    async fn cancel_execution_with_outcome(
        &self,
        id: i64,
        e: ExecutionId,
    ) -> Result<CancellationOutcome, crate::SessionExecutionControlError> {
        let result = async {
            let session = session_id(id)?;
            let dispatch = self.session_dispatch(session);
            let _submission = dispatch.submission.lock().await;
            let was_paused = self
                .kernel()
                .reader
                .configuration(session)
                .await
                .map_err(kernel_error)?
                .message_queue_paused;
            self.persist_message_queue_pause(session, true).await?;
            let outcome = SessionManager::cancel_execution_with_outcome(self, id, e).await?;
            self.resume_empty_queue_after_stop(session, was_paused)
                .await?;
            Ok::<_, AppError>(outcome)
        }
        .await;
        result.map_err(|e| crate::SessionExecutionControlError::internal_error(&e))
    }
    async fn cancel_execution_attempt_with_outcome(
        &self,
        id: i64,
        execution: ExecutionId,
        generation: AttemptGeneration,
    ) -> Result<CancellationOutcome, crate::SessionExecutionControlError> {
        SessionManager::cancel_execution_attempt_with_outcome(self, id, execution, generation)
            .await
            .map_err(|error| crate::SessionExecutionControlError::internal_error(&error))
    }

    async fn cancel_session_with_outcome(
        &self,
        id: i64,
    ) -> Result<CancellationOutcome, crate::SessionExecutionControlError> {
        self.cancel_session_tree(id, true)
            .await
            .map_err(|e| crate::SessionExecutionControlError::internal_error(&e))
    }
    async fn list_scheduled_jobs(
        &self,
    ) -> Result<Vec<agena_scheduler::ScheduledJob>, crate::SessionExecutionControlError> {
        match self.tool_executor().scheduler() {
            Some(scheduler) => scheduler
                .list()
                .await
                .map_err(|e| crate::SessionExecutionControlError::internal_error(&e)),
            None => Ok(Vec::new()),
        }
    }
    async fn list_session_schedules(
        &self,
        session_id: i64,
    ) -> Result<Vec<agena_scheduler::ScheduledJob>, crate::SessionExecutionControlError> {
        match self.tool_executor().scheduler() {
            Some(scheduler) => scheduler
                .list_filtered(Some(session_id), false)
                .await
                .map_err(|error| crate::SessionExecutionControlError::internal_error(&error)),
            None => Ok(Vec::new()),
        }
    }

    async fn set_session_schedule_paused(
        &self,
        session_id: i64,
        schedule_id: uuid::Uuid,
        paused: bool,
    ) -> Result<Option<agena_scheduler::ScheduledJob>, crate::SessionExecutionControlError> {
        match self.tool_executor().scheduler() {
            Some(scheduler) => scheduler
                .set_session_job_paused(schedule_id, session_id, paused)
                .await
                .map_err(|error| crate::SessionExecutionControlError::internal_error(&error)),
            None => Ok(None),
        }
    }

    async fn delete_session_schedule(
        &self,
        session_id: i64,
        schedule_id: uuid::Uuid,
    ) -> Result<bool, crate::SessionExecutionControlError> {
        match self.tool_executor().scheduler() {
            Some(scheduler) => scheduler
                .remove_session_job(schedule_id, session_id)
                .await
                .map_err(|error| crate::SessionExecutionControlError::internal_error(&error)),
            None => Ok(false),
        }
    }

    fn scheduler_available(&self) -> bool {
        self.tool_executor().scheduler().is_some()
    }
    async fn selected_model(
        &self,
        id: i64,
    ) -> Result<Option<ModelRef>, crate::SessionExecutionControlError> {
        let session = self
            .get_session(id)
            .await
            .map_err(|e| crate::SessionExecutionControlError::internal_error(&e))?;
        self.state
            .load()
            .providers
            .resolve_default_model_selection(&session.execution.selection)
            .map_err(|e| crate::SessionExecutionControlError::internal_error(&e))
    }
}
pub(super) fn validate_answers(
    input: &agena_domain::UserInputRequest,
    reply: &agena_domain::UserInputReply,
) -> Result<(), AppError> {
    if reply.kind != UserInputReplyKind::Submit {
        return Ok(());
    }
    if input.questions.iter().enumerate().any(|(index, question)| {
        !question.optional && !reply.answers.contains_key(&index.to_string())
    }) {
        return Err(AppError::Config(
            "answer all required questions before submitting".into(),
        ));
    }
    for (key, answers) in &reply.answers {
        let index = key
            .parse::<usize>()
            .ok()
            .filter(|index| key == &index.to_string())
            .ok_or_else(|| AppError::Config("answer references an unknown question".into()))?;
        let question = input
            .questions
            .get(index)
            .ok_or_else(|| AppError::Config("answer references an unknown question".into()))?;
        if answers.is_empty() || answers.iter().any(|a| a.trim().is_empty()) {
            return Err(AppError::Config(
                "an answer must include a selected option or text".into(),
            ));
        }
        if !question.multiple && answers.len() != 1 {
            return Err(AppError::Config(format!(
                "question {index} accepts exactly one answer"
            )));
        }
        if question.custom_option_index().is_none()
            && answers.iter().any(|a| {
                !question
                    .options
                    .iter()
                    .filter(|o| !o.custom)
                    .any(|o| o.label.trim() == a.trim())
            })
        {
            return Err(AppError::Config("answer includes an unknown option".into()));
        }
    }
    Ok(())
}
#[cfg(test)]
mod permission_tests;
#[cfg(test)]
mod queue_tests;

#[cfg(test)]
mod profile_tests;
