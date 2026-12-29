use super::*;
use crate::session::usage as context_usage;
use crate::{
    SessionExecutionCommandError, SessionExecutionCommandOutcome, SessionExecutionCommandService,
};
use agena_domain::{
    CancellationOutcome, CancellationResult, PermissionMode, PermissionReplyKind, PermissionScope,
    UserInputReplyKind,
};

impl SessionManager {
    pub(super) async fn require_writable_session(
        &self,
        session: SessionId,
    ) -> Result<(), AppError> {
        let configuration = read_with_busy_retry(session, "require_writable_session", || {
            self.kernel().reader.configuration(session)
        })
        .await?;
        require_writable_session_configuration(&configuration)
    }

    /// Resolves and validates the agent profile and initial settings before creating a session.
    pub fn prepare_session_profile(
        &self,
        workspace_id: Option<i64>,
        configuration: SessionConfiguration,
        requested: Option<String>,
        use_default: bool,
    ) -> futures_util::future::BoxFuture<'_, Result<SessionConfiguration, AppError>> {
        Box::pin(self.prepare_session_profile_boxed(
            workspace_id,
            configuration,
            requested,
            use_default,
        ))
    }

    async fn prepare_session_profile_boxed(
        &self,
        workspace_id: Option<i64>,
        mut configuration: SessionConfiguration,
        requested: Option<String>,
        use_default: bool,
    ) -> Result<SessionConfiguration, AppError> {
        if let Some(agent) = configuration.external_agent.as_ref() {
            self.resolve_external_agent(agent)?;
            if self.is_acp_scope() {
                let workspace = workspace_id.ok_or_else(|| {
                    AppError::Config("ACP sessions require a project workspace.".into())
                })?;
                self.workspace_root_by_id(workspace).await?;
            }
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
        let resolved_profile = if configuration.profile.is_none() && configuration.owner.is_some() {
            self.conversation_profile(&configuration, &state)
                .await?
                .definition
        } else if validate_mode {
            state
                .config
                .validate_session_profile(
                    configuration.profile.as_deref(),
                    configuration.relation_kind,
                )
                .map_err(AppError::Config)?
        } else {
            state
                .config
                .resolve_session_profile(
                    configuration.profile.as_deref(),
                    configuration.relation_kind,
                )
                .map_err(AppError::Config)?
        };
        if let agena_domain::AgentRuntimeConfig::Acp { agent, options, .. } =
            &resolved_profile.runtime
        {
            self.resolve_external_agent(agent)?;
            if configuration.external_agent.is_none() {
                configuration.external_agent = Some(agent.clone());
                if configuration.external_agent_selection.is_empty() && !options.is_empty() {
                    configuration.external_agent_selection = options.clone();
                }
            }
        }
        self.validate_session_permission_configuration(workspace_id, &configuration)
            .await?;
        Ok(configuration)
    }

    /// Change the selected profile atomically without replacing independent
    /// session prompt/permission/model overrides. This also repairs missing profiles.
    pub fn set_session_profile(
        &self,
        id: i64,
        profile: Option<String>,
    ) -> futures_util::future::BoxFuture<'_, Result<(), AppError>> {
        Box::pin(self.set_session_profile_boxed(id, profile))
    }

    async fn set_session_profile_boxed(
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
        require_writable_session_configuration(&snapshot.configuration)?;
        let selected = profile.unwrap_or_default();
        let mut probe_configuration = snapshot.configuration.clone();
        probe_configuration.external_agent = None;
        probe_configuration.external_agent_selection.clear();
        let prepared = self
            .prepare_session_profile(
                snapshot.metadata.workspace_id,
                probe_configuration,
                Some(selected.clone()),
                false,
            )
            .await?;
        if !self.is_acp_scope()
            && snapshot.configuration.external_agent != prepared.external_agent
        {
            let has_history = snapshot.summary.user_message_count > 0
                || snapshot.configuration.native_session_link().is_some();
            if has_history {
                return Err(AppError::Config(
                    "Cannot switch execution backend on a session that already has messages. Start a new session instead.".into(),
                ));
            }
            let change = match prepared.external_agent.clone() {
                Some(agent) => SessionConfigurationChange {
                    external_agent: Some(agent),
                    external_agent_selection: (!prepared.external_agent_selection.is_empty()).then(
                        || agena_storage::kernel::ExternalAgentSelectionChange {
                            expected: snapshot.configuration.external_agent_selection.clone(),
                            selection: prepared.external_agent_selection.clone(),
                        },
                    ),
                    ..Default::default()
                },
                None => SessionConfigurationChange {
                    clear_external_agent: true,
                    ..Default::default()
                },
            };
            self.kernel()
                .sessions
                .configure(RequestId::new(), session, change)
                .await
                .map_err(kernel_error)?;
        }
        let refreshed = self
            .kernel()
            .reader
            .metadata(session)
            .await
            .map_err(kernel_error)?;
        self.kernel()
            .sessions
            .update_metadata(
                RequestId::new(),
                session,
                MetadataChange {
                    expected_version: Some(refreshed.metadata_version.get()),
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

    /// Creates a new persisted session from `request` and returns its `SessionSummary`.
    pub fn create_session(
        &self,
        request: SessionCreateRequest,
    ) -> futures_util::future::BoxFuture<'_, Result<Session, AppError>> {
        Box::pin(self.create_session_boxed(request))
    }

    async fn create_session_boxed(
        &self,
        request: SessionCreateRequest,
    ) -> Result<Session, AppError> {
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
        let patch = state
            .executor
            .plugin_manager()
            .dispatch_session_start(agena_plugin_host::SessionStartInput {
                session_id: metadata.id.get(),
                source: agena_plugin_host::SessionStartSource::Startup,
                workspace_root: state.executor.workspace_root().to_string_lossy().into(),
                model: None,
            })
            .await;
        if let Ok(patch) = patch {
            if let Some(context) = patch.additional_context {
                self.kernel()
                    .executor
                    .deliver(
                        RequestId::new(),
                        metadata.id,
                        format!("session-start-context:{}", metadata.id.get()),
                        serde_json::json!({"text":context}),
                    )
                    .await
                    .map_err(kernel_error)?;
            }
            if let Some(message) = patch.initial_user_message {
                if let Ok(options) = self
                    .options_for_session(metadata.id, &ExecutionSelection::default())
                    .await
                {
                    self.submit(crate::SessionUserRunRequest::new(
                        metadata.id.get(),
                        options,
                        ComposerDocument(vec![ComposerNode::Text { text: message }]),
                    ))
                    .await?;
                } else {
                    let command = RequestId::new();
                    persist(|| {
                        self.kernel().executor.deliver(
                            command,
                            metadata.id,
                            format!("session-start-message:{}", metadata.id.get()),
                            serde_json::json!({"text":message,"wake":false}),
                        )
                    })
                    .await
                    .map_err(kernel_error)?;
                }
            }
        }
        self.get_session(metadata.id.get()).await
    }
    /// Updates the human-readable title of an existing session.
    pub fn rename_session(
        &self,
        id: i64,
        title: String,
    ) -> futures_util::future::BoxFuture<'_, Result<Session, AppError>> {
        Box::pin(self.rename_session_boxed(id, title))
    }

    async fn rename_session_boxed(&self, id: i64, title: String) -> Result<Session, AppError> {
        let session = session_id(id)?;
        self.require_writable_session(session).await?;
        self.kernel()
            .sessions
            .update_metadata(
                RequestId::new(),
                session,
                MetadataChange {
                    title: Some(title),
                    ..Default::default()
                },
            )
            .await
            .map_err(kernel_error)?;
        self.get_session(id).await
    }
    /// Persist a new model/option selection without starting a run.
    ///
    /// This is the explicit switch path: it refuses a target model whose prompt
    /// window cannot hold the conversation, so the user is told to compact
    /// before the selection is committed. A run that carries a smaller model
    /// instead goes through [`Self::update_session_selection`], which does not
    /// gate — the run loop compacts automatically there.
    pub fn switch_session_selection(
        &self,
        id: i64,
        options: SessionRunOptions,
    ) -> futures_util::future::BoxFuture<'_, Result<(), AppError>> {
        Box::pin(self.switch_session_selection_boxed(id, options))
    }

    async fn switch_session_selection_boxed(
        &self,
        id: i64,
        options: SessionRunOptions,
    ) -> Result<(), AppError> {
        self.require_writable_session(session_id(id)?).await?;
        self.ensure_model_fits_session(id, &options.model).await?;
        self.persist_submission_selection(id, options).await
    }
    /// Clears the explicit model/provider selection override on a session so it inherits defaults.
    pub fn clear_session_selection(
        &self,
        id: i64,
    ) -> futures_util::future::BoxFuture<'_, Result<(), AppError>> {
        Box::pin(self.clear_session_selection_boxed(id))
    }

    async fn clear_session_selection_boxed(&self, id: i64) -> Result<(), AppError> {
        self.require_writable_bot_history(id).await?;
        let session = session_id(id)?;
        let snapshot = self
            .kernel()
            .reader
            .control_snapshot(session, 1)
            .await
            .map_err(kernel_error)?;
        require_writable_session_configuration(&snapshot.configuration)?;
        let state = self.state_for_session(session).await?;
        let profile = self
            .conversation_profile(&snapshot.configuration, &state)
            .await?;
        let selection = state.config.selection_with_profile(
            &snapshot.configuration,
            &ExecutionSelection::default(),
            &profile.definition,
        );
        if let Some(model) = state
            .providers
            .resolve_default_model_selection(&selection)?
        {
            self.ensure_model_fits_session(id, &model).await?;
        }
        self.kernel()
            .sessions
            .patch_selection(
                RequestId::new(),
                session,
                snapshot.metadata.metadata_version.get(),
                vec![
                    SelectionChange::Model(None),
                    SelectionChange::ThinkingMode(None),
                    SelectionChange::SpeedMode(None),
                    SelectionChange::Verbosity(None),
                    SelectionChange::ParallelToolCalls(None),
                ],
            )
            .await
            .map_err(kernel_error)?;
        Ok(())
    }

    /// Updates a session's provider/adapter/model/variant `ExecutionSelection` override.
    pub fn update_session_selection(
        &self,
        id: i64,
        options: SessionRunOptions,
    ) -> futures_util::future::BoxFuture<'_, Result<(), AppError>> {
        Box::pin(self.update_session_selection_boxed(id, options))
    }

    async fn update_session_selection_boxed(
        &self,
        id: i64,
        options: SessionRunOptions,
    ) -> Result<(), AppError> {
        let session = session_id(id)?;
        self.require_writable_session(session).await?;
        let commands = &self.kernel().sessions;
        let changes = [
            SelectionChange::Model(Some(options.model)),
            SelectionChange::ThinkingMode(options.thinking_mode),
            SelectionChange::SpeedMode(options.speed_mode),
            SelectionChange::Verbosity(options.verbosity),
            SelectionChange::ParallelToolCalls(options.model_supports_parallel_tool_calls),
        ];
        // Admit every field command before waiting so the writer can group commit.
        // Await every receipt, including when another field command fails.
        let results = futures_util::future::join_all(
            changes
                .into_iter()
                .map(|change| commands.update_selection(RequestId::new(), session, change)),
        )
        .await;
        for result in results {
            result.map_err(kernel_error)?;
        }
        Ok(())
    }
    /// Persist only the fields the user selected, never a resolved profile or
    /// provider fallback. Complete internal selections retain their old contract.
    pub(super) async fn persist_submission_selection(
        &self,
        id: i64,
        options: SessionRunOptions,
    ) -> Result<(), AppError> {
        let Some(selection) = options.selection_override.as_ref() else {
            return self.update_session_selection(id, options).await;
        };
        let mut changes = Vec::new();
        let explicit_route = selection.provider.is_some()
            || selection.adapter.is_some()
            || selection.model.is_some();
        if explicit_route {
            // Public run requests carry complete ModelRef values; delegated
            // requests can change just a provider, adapter, or model. Persist
            // their resolved route without pinning mode-only inherited routes.
            let model = selection
                .model_ref()
                .map_err(|error| AppError::Config(error.to_string()))?
                .unwrap_or_else(|| options.model.clone());
            changes.push(SelectionChange::Model(Some(model)));
            // A newly selected route resets the previous route's mode choices.
            // Keep only explicit mode inputs, matching ExecutionSelection cascade.
            changes.push(SelectionChange::ThinkingMode(
                selection.thinking_mode.clone(),
            ));
            changes.push(SelectionChange::SpeedMode(selection.speed_mode.clone()));
            changes.push(SelectionChange::Verbosity(selection.verbosity.clone()));
            changes.push(SelectionChange::ParallelToolCalls(
                selection.parallel_tool_calls,
            ));
        } else {
            if let Some(value) = &selection.thinking_mode {
                changes.push(SelectionChange::ThinkingMode(Some(value.clone())));
            }
            if let Some(value) = &selection.speed_mode {
                changes.push(SelectionChange::SpeedMode(Some(value.clone())));
            }
            if let Some(value) = &selection.verbosity {
                changes.push(SelectionChange::Verbosity(Some(value.clone())));
            }
            if let Some(value) = selection.parallel_tool_calls {
                changes.push(SelectionChange::ParallelToolCalls(Some(value)));
            }
        }
        if !changes.is_empty() {
            let session = session_id(id)?;
            let metadata = self
                .kernel()
                .reader
                .metadata(session)
                .await
                .map_err(kernel_error)?;
            self.kernel()
                .sessions
                .patch_selection(
                    RequestId::new(),
                    session,
                    metadata.metadata_version.get(),
                    changes,
                )
                .await
                .map_err(kernel_error)?;
        }
        Ok(())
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
    /// Sets a raw model override string on an existing session.
    pub fn set_session_model_override(
        &self,
        id: i64,
        model: ModelRef,
    ) -> futures_util::future::BoxFuture<'_, Result<Session, AppError>> {
        Box::pin(self.set_session_model_override_boxed(id, model))
    }

    async fn set_session_model_override_boxed(
        &self,
        id: i64,
        model: ModelRef,
    ) -> Result<Session, AppError> {
        let session = session_id(id)?;
        self.require_writable_session(session).await?;
        self.ensure_model_fits_session(id, &model).await?;
        self.kernel()
            .sessions
            .update_selection(
                RequestId::new(),
                session,
                SelectionChange::Model(Some(model)),
            )
            .await
            .map_err(kernel_error)?;
        self.get_session(id).await
    }
    /// Replaces the inline `PermissionConfig` override attached to a session.
    pub fn set_session_permission(
        &self,
        id: i64,
        permission: agena_domain::PermissionConfig,
    ) -> futures_util::future::BoxFuture<'_, Result<(), AppError>> {
        Box::pin(self.set_session_permission_boxed(id, permission))
    }

    async fn set_session_permission_boxed(
        &self,
        id: i64,
        permission: agena_domain::PermissionConfig,
    ) -> Result<(), AppError> {
        self.update_session_permission(id, Some(permission), None)
            .await
    }

    /// Assigns or clears a named access-control permission profile on a session.
    pub fn set_session_permission_profile(
        &self,
        id: i64,
        profile: Option<String>,
    ) -> futures_util::future::BoxFuture<'_, Result<(), AppError>> {
        Box::pin(self.set_session_permission_profile_boxed(id, profile))
    }

    async fn set_session_permission_profile_boxed(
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
        require_writable_session_configuration(&saved)?;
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
    /// Forks an existing session at an optional message boundary into a new child session.
    pub fn fork_session(
        &self,
        request: crate::SessionForkRequest,
    ) -> futures_util::future::BoxFuture<'_, Result<Session, AppError>> {
        Box::pin(self.fork_session_boxed(request))
    }

    async fn fork_session_boxed(
        &self,
        request: crate::SessionForkRequest,
    ) -> Result<Session, AppError> {
        self.require_bot_branch_allowed(request.session_id).await?;
        let session = session_id(request.session_id)?;
        self.require_writable_session(session).await?;
        self.validate_existing_session_permissions(session).await?;
        self.check_version(session, request.expected_version)
            .await?;
        if let Some(conversation_mode) = request.conversation_mode.filter(|mode| {
            matches!(
                mode,
                agena_domain::ConversationMode::Btw | agena_domain::ConversationMode::Side
            )
        }) {
            if self
                .kernel()
                .reader
                .control_snapshot(session, 0)
                .await
                .map_err(kernel_error)?
                .configuration
                .external_agent
                .is_some()
            {
                return self
                    .fork_external_agent_conversation(session, request.title, conversation_mode)
                    .await;
            }
        }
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
        self.get_session(fork.id.get()).await
    }
    /// Rewinds a session's conversation and/or workspace checkpoint state to an earlier turn.
    pub fn rewind_session(
        &self,
        request: crate::SessionRewindRequest,
    ) -> futures_util::future::BoxFuture<'_, Result<(Session, ComposerDocument), AppError>> {
        Box::pin(self.rewind_session_boxed(request))
    }

    async fn rewind_session_boxed(
        &self,
        request: crate::SessionRewindRequest,
    ) -> Result<(Session, ComposerDocument), AppError> {
        self.require_writable_bot_history(request.session_id)
            .await?;
        if request.mode == crate::RewindMode::Fork {
            self.require_bot_branch_allowed(request.session_id).await?;
        }
        let session = session_id(request.session_id)?;
        self.require_writable_session(session).await?;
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
                let native_rewind = self
                    .try_fork_external_agent_for_rewind(session, message)
                    .await;
                let truncated = if let Some(native) = native_rewind {
                    match self
                        .kernel()
                        .sessions
                        .rewind_external_agent(RequestId::new(), session, native)
                        .await
                    {
                        Ok(rewound) => Ok(rewound),
                        Err(error) => {
                            tracing::debug!(
                                %error,
                                "fork-backed native rewind commit failed; falling back to local truncate"
                            );
                            self.kernel()
                                .sessions
                                .truncate(RequestId::new(), session, message)
                                .await
                        }
                    }
                } else {
                    self.kernel()
                        .sessions
                        .truncate(RequestId::new(), session, message)
                        .await
                };
                if truncated.is_ok() {
                    // Close any idle warm peer bound to the retracted native session,
                    // and sync permissions if a new forked native session was linked.
                    self.close_idle_external_agent(session).await;
                    if self.is_acp_scope() {
                        self.sync_persisted_acp_session_permissions(session).await;
                    }
                }
                truncated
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
    pub fn clear_session(
        &self,
        id: i64,
        mode: crate::SessionClearMode,
    ) -> futures_util::future::BoxFuture<'_, Result<Session, AppError>> {
        Box::pin(self.clear_session_boxed(id, mode))
    }

    async fn clear_session_boxed(
        &self,
        id: i64,
        mode: crate::SessionClearMode,
    ) -> Result<Session, AppError> {
        self.require_writable_bot_history(id).await?;
        let session = session_id(id)?;
        self.require_writable_session(session).await?;
        self.cancel_active_execution_with_outcome(id).await?;
        let command = RequestId::new();
        let kernel_mode: agena_storage::kernel::ClearMode = mode.into();
        persist(|| self.kernel().sessions.clear(command, session, kernel_mode))
            .await
            .map_err(kernel_error)?;
        self.end_session_runtime_resources(id).await;
        self.schedule_memory(session, None);
        self.get_session(id).await
    }
    pub(super) async fn end_session_runtime_resources(&self, id: i64) {
        self.mcp_app_views.end_session(id);
        if let Ok(session) = session_id(id)
            && let Ok(state) = self.state_for_session(session).await
        {
            state.executor.release_session_mcp(id).await;
        }
    }
    /// Permanently deletes a session and cancels any active run associated with it.
    pub fn delete_session(
        &self,
        id: i64,
    ) -> futures_util::future::BoxFuture<'_, Result<(), AppError>> {
        Box::pin(self.delete_session_boxed(id))
    }

    async fn delete_session_boxed(&self, id: i64) -> Result<(), AppError> {
        let session = session_id(id)?;
        self.require_writable_session(session).await?;
        self.cancel_active_execution_with_outcome(id).await?;
        if let Some(monitors) = self.tool_executor().monitor_registry() {
            monitors.stop_session(id);
        }
        self.end_session_runtime_resources(id).await;
        let command = RequestId::new();
        persist(|| self.kernel().sessions.delete(command, session))
            .await
            .map_err(kernel_error)?;
        self.stop_session_lsp(id).await;
        Ok(())
    }
    /// Withdraws a queued or pending user message before it is consumed by a model turn.
    pub fn withdraw_user_message(
        &self,
        id: i64,
        message: i64,
    ) -> futures_util::future::BoxFuture<'_, Result<Session, AppError>> {
        Box::pin(self.withdraw_user_message_boxed(id, message))
    }

    async fn withdraw_user_message_boxed(
        &self,
        id: i64,
        message: i64,
    ) -> Result<Session, AppError> {
        self.require_writable_bot_history(id).await?;
        let session = session_id(id)?;
        self.require_writable_session(session).await?;
        self.kernel()
            .sessions
            .withdraw(RequestId::new(), session, entry_id(message)?)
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
    /// Returns the active `SessionExecutionAttempt` for a session, if a run is in flight.
    pub fn active_execution(
        &self,
        id: i64,
    ) -> futures_util::future::BoxFuture<'_, Option<agena_domain::ExecutionLifecycle>> {
        Box::pin(self.active_execution_boxed(id))
    }

    async fn active_execution_boxed(&self, id: i64) -> Option<agena_domain::ExecutionLifecycle> {
        self.kernel()
            .reader
            .control_snapshot(session_id(id).ok()?, 128)
            .await
            .ok()?
            .active_execution
            .clone()
    }
    /// Returns `true` if session `id` currently has an active in-flight execution.
    pub fn is_run_active(&self, id: i64) -> futures_util::future::BoxFuture<'_, bool> {
        Box::pin(self.is_run_active_boxed(id))
    }

    async fn is_run_active_boxed(&self, id: i64) -> bool {
        self.active_execution(id).await.is_some()
    }
    /// Cancels the currently active execution for a session and reports the cancellation outcome.
    pub fn cancel_active_execution_with_outcome(
        &self,
        id: i64,
    ) -> futures_util::future::BoxFuture<'_, Result<CancellationOutcome, AppError>> {
        Box::pin(self.cancel_active_execution_with_outcome_boxed(id))
    }

    async fn cancel_active_execution_with_outcome_boxed(
        &self,
        id: i64,
    ) -> Result<CancellationOutcome, AppError> {
        self.cancel_session_tree(id, false).await
    }

    /// Pauses or resumes draining of queued follow-up user messages for a session.
    pub fn set_message_queue_paused(
        &self,
        id: i64,
        paused: bool,
    ) -> futures_util::future::BoxFuture<'_, Result<(), AppError>> {
        Box::pin(self.set_message_queue_paused_boxed(id, paused))
    }

    async fn set_message_queue_paused_boxed(&self, id: i64, paused: bool) -> Result<(), AppError> {
        if !paused {
            self.require_writable_bot_history(id).await?;
        }
        let session = session_id(id)?;
        self.require_writable_session(session).await?;
        let dispatch = self.session_dispatch(session);
        let _submission = dispatch.submission.lock().await;
        self.persist_message_queue_pause(session, paused).await?;
        if !paused {
            self.restore_queued_executions(session).await?;
        }
        Ok(())
    }

    async fn persist_message_queue_pause(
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
        let mut restored_user_message = None;
        let mut restored_user_run_id = None;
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
            let was_paused = self
                .kernel()
                .reader
                .configuration(session)
                .await
                .map_err(kernel_error)?
                .message_queue_paused;
            self.persist_message_queue_pause(session, true).await?;
            let mut after = None;
            let mut cancelled_any = false;
            loop {
                let page = self
                    .kernel()
                    .reader
                    .active_executions(session, after, 128)
                    .await
                    .map_err(kernel_error)?;
                for execution in &page.executions {
                    if preserve_queue && execution.phase == ExecutionPhase::Queued {
                        // Stop fences the queue before cancelling the active owner;
                        // preserved follow-ups are not themselves cancellations.
                        continue;
                    }
                    found = true;
                    cancelled_any = true;
                    let outcome = self
                        .cancel_execution_with_outcome(session.get(), execution.id)
                        .await?;
                    if restored_user_message.is_none()
                        && restored_user_run_id.is_none()
                        && (outcome.restored_user_message.is_some()
                            || outcome.restored_user_run_id.is_some())
                    {
                        restored_user_message = outcome.restored_user_message;
                        restored_user_run_id = outcome.restored_user_run_id;
                    }
                }
                if !page.has_more {
                    break;
                }
                after = page.next;
            }
            if preserve_queue {
                if cancelled_any {
                    self.resume_empty_queue_after_stop(session, was_paused)
                        .await?;
                } else if !was_paused {
                    // Nothing was actually running: leave the queue as it was
                    // before this no-op stop fenced admission.
                    self.persist_message_queue_pause(session, false).await?;
                }
            }
            if let Some(monitors) = self.tool_executor().monitor_registry() {
                monitors.stop_session(session.get());
            }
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
        let mut outcome: CancellationOutcome = if found {
            CancellationResult::CancellationRequested
        } else {
            CancellationResult::NotFound
        }
        .into();
        outcome.restored_user_message = restored_user_message;
        outcome.restored_user_run_id = restored_user_run_id;
        Ok(outcome)
    }

    /// Restores the composer input of a cancelled user turn that committed no
    /// assistant output. The user entry is withdrawn atomically by the kernel;
    /// the returned document lets clients put the text back in the editor.
    async fn restore_cancelled_user_run(
        &self,
        session: SessionId,
        before: &agena_storage::kernel::ExecutionView,
    ) -> (Option<agena_domain::ComposerDocument>, Option<i64>) {
        if before.purpose != agena_storage::kernel::ExecutionPurpose::Message {
            return (None, None);
        }
        let Ok(configuration) = self.kernel().reader.configuration(session).await else {
            return (None, None);
        };
        if configuration.relation_kind.is_subagent() {
            // Internal subagent timeouts and parent stops must not withdraw an
            // assignment turn while its settlement still needs that execution.
            return (None, None);
        }
        let Ok(entry) = self.kernel().reader.entry(session, before.message_id).await else {
            return (None, None);
        };
        if entry.response_entry_id.is_some() {
            return (None, None);
        }
        let agena_storage::kernel::EntryPayload::User { document, .. } = &entry.payload else {
            return (None, None);
        };
        let document = document.clone();
        let request = RequestId::new();
        if self
            .kernel()
            .sessions
            .withdraw(request, session, before.message_id)
            .await
            .is_err()
        {
            return (None, None);
        }
        (Some(document), Some(before.message_id.get()))
    }

    /// Cancels a specific execution attempt by session and execution ID and returns its outcome.
    pub fn cancel_execution_with_outcome(
        &self,
        id: i64,
        execution: ExecutionId,
    ) -> futures_util::future::BoxFuture<'_, Result<CancellationOutcome, AppError>> {
        Box::pin(self.cancel_execution_with_outcome_boxed(id, execution))
    }

    async fn cancel_execution_with_outcome_boxed(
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
        let mut outcome: CancellationOutcome = CancellationResult::CancellationRequested.into();
        let (restored_user_message, restored_user_run_id) =
            self.restore_cancelled_user_run(session, &before).await;
        outcome.restored_user_message = restored_user_message;
        outcome.restored_user_run_id = restored_user_run_id;
        Ok(outcome)
    }
    /// Commit a generation-checked fence before signalling external effects.
    /// The accepted cancellation owns its handoff even if the HTTP waiter goes
    /// away while the kernel is committing the command.
    pub fn cancel_execution_attempt_with_outcome(
        &self,
        id: i64,
        execution: ExecutionId,
        generation: AttemptGeneration,
    ) -> futures_util::future::BoxFuture<'_, Result<CancellationOutcome, AppError>> {
        Box::pin(self.cancel_execution_attempt_with_outcome_boxed(id, execution, generation))
    }

    async fn cancel_execution_attempt_with_outcome_boxed(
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

    /// Delivers mid-run steering input to an active native or external-agent session execution.
    pub fn steer_input(
        &self,
        id: i64,
        document: ComposerDocument,
    ) -> futures_util::future::BoxFuture<'_, Result<(), AppError>> {
        Box::pin(self.steer_input_boxed(id, document))
    }

    async fn steer_input_boxed(&self, id: i64, document: ComposerDocument) -> Result<(), AppError> {
        let session = session_id(id)?;
        self.require_writable_bot_history(id).await?;
        self.require_writable_session(session).await?;
        if self.external_agent(session).await?.is_some() {
            if matches!(
                self.steer_external_agent(session, &document).await?,
                super::external_agent::steering::SteerAttempt::Delivered
            ) {
                return Ok(());
            }
            let session_view = self.get_session(id).await?;
            let options = self
                .options_for_session(session, &session_view.execution.selection)
                .await?;
            let author = agena_domain::MessageAuthor::instance_operator();
            let origin =
                agena_domain::MessageOrigin::local(agena_domain::LocalSurface::Api, id.to_string());
            self.submit(
                crate::SessionUserRunRequest::new(id, options, document)
                    .with_identity(Some(author), Some(origin)),
            )
            .await?;
            return Ok(());
        }

        // For native sessions with an actively running execution, prepare the
        // full multimodal document (text, images, files, skills) and inject it
        // into the running execution via a durable targeted delivery:
        // - During StreamingModel, preempts the in-flight stream so the next
        //   round immediately consumes all batched steering messages.
        // - During ExecutingTools, leaves running tools undisturbed so steering
        //   takes effect right before the next model call.
        let dispatch = self.session_dispatch(session);
        if let Some(running) = dispatch.active_running() {
            let has_activity = document
                .0
                .iter()
                .any(|node| !matches!(node, agena_domain::ComposerNode::Text { .. }));
            if !has_activity && document.text().trim().is_empty() {
                return Err(AppError::Config(
                    "steering message must not be empty".into(),
                ));
            }
            let steer_id = RequestId::new();
            let state = self.state_for_session(session).await?;
            let context = self
                .execution_context_for_submission(session, &state, None)
                .await?;
            let mut prepared_doc = self
                .submit_hook(session, document.clone(), &state)
                .await?;
            let model_context = if super::mcp_skills::has_mcp_skill_reference(&prepared_doc) {
                let resource_executor = state.executor.for_session_resource_context(&context);
                super::mcp_skills::selected_mcp_skill_context(
                    &resource_executor,
                    &mut prepared_doc,
                    context.owner.is_none() && context.channel_authority.is_none(),
                )
                .await?
            } else {
                Vec::new()
            };
            let (prepared_doc, blobs) = self
                .prepare_user_media_with_state(
                    session,
                    super::media::MediaTarget::Provider(running.model.clone()),
                    prepared_doc,
                    steer_id,
                    state,
                    Some(context),
                )
                .await?;
            let payload = serde_json::json!({
                "kind": "user_steer",
                "steer_id": steer_id.to_string(),
                "document": prepared_doc,
                "model_context": model_context,
            });
            if serde_json::to_vec(&payload)?.len() <= 64 * 1024 {
                dispatch.insert_steer_blobs(running.execution, steer_id, blobs);
                match persist(|| {
                    self.kernel().executor.deliver_to_execution(
                        steer_id,
                        session,
                        running.execution,
                        format!("user-steer:{steer_id}"),
                        payload.clone(),
                    )
                })
                .await
                {
                    Ok(_) => {
                        let _ = running.preempt_in_flight_stream();
                        return Ok(());
                    }
                    Err(KernelError::Conflict(_)) => {
                        // The running execution finished just before delivery;
                        // release staged steer blobs and fall through to submit
                        // as a normal turn so no input is lost.
                        let _ = dispatch.take_steer_blobs(running.execution, steer_id);
                    }
                    Err(error) => {
                        let _ = dispatch.take_steer_blobs(running.execution, steer_id);
                        return Err(kernel_error(error));
                    }
                }
            }
        }

        // Idle session, oversized payload, or terminal-race fallback:
        // submit as a normal committed turn.
        let session_view = self.get_session(id).await?;
        let options = self
            .options_for_session(session, &session_view.execution.selection)
            .await?;
        self.submit(crate::SessionUserRunRequest::new(id, options, document))
            .await?;
        Ok(())
    }
    /// Submits a user's `PermissionReply` for a suspended permission prompt and resumes execution.
    pub fn reply_permission(
        &self,
        request: crate::SessionPermissionReplyRequest,
    ) -> futures_util::future::BoxFuture<'_, Result<(), AppError>> {
        Box::pin(self.reply_permission_boxed(request))
    }

    async fn reply_permission_boxed(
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
    /// Submits a user's answers for a suspended `ask_user` prompt and resumes execution.
    pub fn reply_user_input(
        &self,
        request: crate::SessionExecutionReplyRequest<agena_domain::UserInputReply>,
    ) -> futures_util::future::BoxFuture<'_, Result<(), AppError>> {
        Box::pin(self.reply_user_input_boxed(request))
    }

    async fn reply_user_input_boxed(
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
    /// Marks a pending interactive permission or user-input request as presented to a client UI.
    pub fn mark_interactive_request_presented(
        &self,
        id: i64,
        request: String,
    ) -> futures_util::future::BoxFuture<'_, Result<(), AppError>> {
        Box::pin(self.mark_interactive_request_presented_boxed(id, request))
    }

    async fn mark_interactive_request_presented_boxed(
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

    async fn end_session_runtime_resources(&self, session_id: i64) {
        SessionManager::end_session_runtime_resources(self, session_id).await;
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
        refresh: bool,
    ) -> Result<agena_domain::ExternalAgentOptions, SessionExecutionCommandError> {
        self.inspect_external_agent_options(session_id, change, preview, refresh)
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

    async fn external_agent_quota_by_agent(
        &self,
        agent: agena_domain::ExternalAgent,
        refresh: bool,
    ) -> Result<agena_domain::ExternalAgentQuota, SessionExecutionCommandError> {
        self.inspect_external_agent_quota_by_agent(agent, refresh)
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
        self.require_writable_session(session)
            .await
            .map_err(command_error)?;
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
        let (media_target, model_context) =
            match self.external_agent(session).await.map_err(command_error)? {
                Some(agent) => {
                    super::external_agent::validate_document(&document).map_err(command_error)?;
                    (super::media::MediaTarget::ExternalAgent(agent), Vec::new())
                }
                None => {
                    let model_context = if super::mcp_skills::has_mcp_skill_reference(&document) {
                        let context = self
                            .execution_context_for_execution(
                                session,
                                &state,
                                Some(request.execution_id),
                            )
                            .await
                            .map_err(command_error)?;
                        let executor = state.executor.for_session_resource_context(&context);
                        super::mcp_skills::selected_mcp_skill_context(
                            &executor,
                            &mut document,
                            context.owner.is_none() && context.channel_authority.is_none(),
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

    async fn list_session_checkpoints(
        &self,
        session: i64,
    ) -> Result<agena_domain::SessionCheckpointListResponse, SessionExecutionCommandError> {
        SessionManager::list_session_checkpoints(self, session)
            .await
            .map_err(command_error)
    }

    async fn session_checkpoint_diff(
        &self,
        session: i64,
        entry_id: i64,
    ) -> Result<agena_domain::SessionCheckpointDiffResponse, SessionExecutionCommandError> {
        SessionManager::session_checkpoint_diff(self, session, entry_id)
            .await
            .map_err(command_error)
    }

    async fn session_team(
        &self,
        session: i64,
    ) -> Result<Option<agena_domain::agent_teams::AgentTeamSnapshot>, SessionExecutionCommandError>
    {
        SessionManager::session_team_snapshot(self, session)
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
    ) -> Result<agena_domain::agent_teams::AgentTeamWorktreeDiff, SessionExecutionCommandError>
    {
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
        // Cancelling one execution must not pause or drain unrelated queued
        // input; a whole-session stop uses cancel_session_with_outcome instead.
        SessionManager::cancel_execution_with_outcome(self, id, e)
            .await
            .map_err(|e| crate::SessionExecutionControlError::internal_error(&e))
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

pub(super) fn require_writable_session_configuration(
    configuration: &SessionConfiguration,
) -> Result<(), AppError> {
    if super::external_agent::is_mirrored_acp_subagent(configuration) {
        return Err(super::external_agent::mirrored_subagent_read_only_error());
    }
    Ok(())
}

#[cfg(test)]
mod queue_tests;

#[cfg(test)]
mod read_only_mirror_tests {
    use super::*;
    use agena_domain::{ExternalAgent, SessionRelationKind};

    #[test]
    fn mirrored_acp_subagent_is_rejected_while_root_and_native_subagents_remain_writable() {
        let mirrored = SessionConfiguration {
            parent_session_id: Some(SessionId::try_from(1).unwrap()),
            relation_kind: SessionRelationKind::Subagent,
            external_agent: Some(ExternalAgent::Antigravity),
            external_agent_mirrored: true,
            ..Default::default()
        };
        let err = require_writable_session_configuration(&mirrored).unwrap_err();
        assert!(matches!(err, AppError::Config(_)));
        assert!(err.to_string().contains("read-only"));
        assert!(err.to_string().contains("parent session"));

        let root_acp = SessionConfiguration {
            relation_kind: SessionRelationKind::Root,
            external_agent: Some(ExternalAgent::Antigravity),
            ..Default::default()
        };
        assert!(require_writable_session_configuration(&root_acp).is_ok());

        let native_subagent = SessionConfiguration {
            parent_session_id: Some(SessionId::try_from(1).unwrap()),
            relation_kind: SessionRelationKind::Subagent,
            external_agent: None,
            ..Default::default()
        };
        assert!(require_writable_session_configuration(&native_subagent).is_ok());

        let native_root = SessionConfiguration::default();
        assert!(require_writable_session_configuration(&native_root).is_ok());
    }
}
