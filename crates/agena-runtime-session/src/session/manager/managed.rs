//! Trusted assistant notices, channel sessions and direct-user authority checks.
use super::*;

impl SessionManager {
    /// Scheduled contact does not interrupt a foreground turn or permission
    /// dialog. With a held dispatch boundary, notice + wake are one commit.
    pub fn retire_channel_session(
        &self,
        id: i64,
    ) -> futures_util::future::BoxFuture<'_, Result<(), AppError>> {
        Box::pin(self.retire_channel_session_boxed(id))
    }

    async fn retire_channel_session_boxed(&self, id: i64) -> Result<(), AppError> {
        let snapshot = self
            .kernel()
            .reader
            .control_snapshot(session_id(id)?, 32)
            .await
            .map_err(kernel_error)?;
        if !snapshot.configuration.message_queue_paused {
            self.set_message_queue_paused(id, true).await?;
        }
        if !snapshot.active_executions.executions.is_empty() || self.is_run_active(id).await {
            self.cancel_active_execution_with_outcome(id).await?;
        }
        Ok(())
    }

    /// Returns `true` when a companion notice is ready to be delivered to a managed session.
    pub fn companion_notice_ready(
        &self,
        id: i64,
    ) -> futures_util::future::BoxFuture<'_, Result<bool, AppError>> {
        Box::pin(self.companion_notice_ready_boxed(id))
    }

    async fn companion_notice_ready_boxed(&self, id: i64) -> Result<bool, AppError> {
        if self.is_run_active(id).await {
            return Ok(false);
        }
        let snapshot = self
            .kernel()
            .reader
            .control_snapshot(session_id(id)?, 32)
            .await
            .map_err(kernel_error)?;
        Ok(!snapshot.configuration.message_queue_paused
            && snapshot.active_executions.executions.is_empty()
            && snapshot.pending_interactions.interactions.is_empty())
    }

    /// Delivers a companion notice into a managed session.
    pub fn deliver_companion_notice<'a>(
        &'a self,
        id: i64,
        origin: i64,
        key: &'a str,
        text: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<bool, AppError>> {
        Box::pin(self.deliver_companion_notice_boxed(id, origin, key, text))
    }

    async fn deliver_companion_notice_boxed(
        &self,
        id: i64,
        origin: i64,
        key: &str,
        text: &str,
    ) -> Result<bool, AppError> {
        self.deliver_isolated_notice(id, "assistant_notice", Some(origin), key, text)
            .await
    }

    /// Delivers an external integration notice into a managed session.
    pub fn deliver_integration_notice<'a>(
        &'a self,
        id: i64,
        key: &'a str,
        text: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<bool, AppError>> {
        Box::pin(self.deliver_integration_notice_boxed(id, key, text))
    }

    async fn deliver_integration_notice_boxed(
        &self,
        id: i64,
        key: &str,
        text: &str,
    ) -> Result<bool, AppError> {
        self.deliver_isolated_notice(id, "integration_notice", None, key, text)
            .await
    }

    async fn deliver_isolated_notice(
        &self,
        id: i64,
        kind: &str,
        origin: Option<i64>,
        key: &str,
        text: &str,
    ) -> Result<bool, AppError> {
        if self.shutdown.is_cancelled() {
            return Ok(false);
        }
        let source = session_id(id)?;
        let dispatch = self.session_dispatch(source);
        let Ok(_submission) = dispatch.submission.try_lock() else {
            return Ok(false);
        };
        self.require_writable_bot_history(id).await?;
        let Ok(_execution) = dispatch.execution.try_lock() else {
            return Ok(false);
        };
        if self
            .active
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .values()
            .any(|run| run.session == source)
        {
            return Ok(false);
        }
        let snapshot = self
            .kernel()
            .reader
            .control_snapshot(source, 32)
            .await
            .map_err(kernel_error)?;
        if snapshot.configuration.message_queue_paused
            || !snapshot.active_executions.executions.is_empty()
            || !snapshot.pending_interactions.interactions.is_empty()
        {
            return Ok(false);
        }
        let options = self
            .options_for_session(
                source,
                &snapshot.metadata.selection.clone().unwrap_or_default(),
            )
            .await?;
        let origin = origin
            .map(EntryId::try_from)
            .transpose()
            .map_err(|e| AppError::Config(e.to_string()))?;
        let permit = match self.reserve_execution() {
            Ok(p) => p,
            Err(_) => return Ok(false),
        };
        let payload = serde_json::json!({"kind":kind,"origin_message_id":origin.map(EntryId::get),"notice_id":key,"text":text});
        let notice = super::deliveries::delivery_text(&payload)?;
        let command = request_key("companion-contact", key);
        let execution = persist(|| async {
            self.kernel()
                .executor
                .deliver_control_notice(
                    command,
                    source,
                    key.to_owned(),
                    payload.clone(),
                    notice.clone(),
                )
                .await
        })
        .await
        .map_err(kernel_error)?
        .value;
        if matches!(
            execution.phase,
            ExecutionPhase::Queued | ExecutionPhase::Running
        ) {
            self.supervise(execution, options, false, permit).await?;
        }
        Ok(true)
    }
    /// Returns the actual direct user-message identity behind a live model
    /// tool call. A background notification/control execution cannot reuse an
    /// old user's words as fresh authority.
    pub fn require_current_user_quote<'a>(
        &'a self,
        id: i64,
        call: i64,
        quote: &'a str,
    ) -> futures_util::future::BoxFuture<'a, Result<i64, AppError>> {
        Box::pin(self.require_current_user_quote_boxed(id, call, quote))
    }

    async fn require_current_user_quote_boxed(
        &self,
        id: i64,
        call: i64,
        quote: &str,
    ) -> Result<i64, AppError> {
        if id <= 0 || quote.trim().is_empty() || quote.len() > 4096 {
            return Err(AppError::Config(
                "operation requires a quotation from the current direct user message".into(),
            ));
        }
        let (_, control) = self.live_tool(id, call)?;
        let view = self
            .kernel()
            .reader
            .execution(control.session, control.execution)
            .await
            .map_err(kernel_error)?;
        if view.purpose != ExecutionPurpose::Message {
            return Err(AppError::Config(
                "automatic notices and control continuations cannot authorize user operations"
                    .into(),
            ));
        }
        let entry = self
            .kernel()
            .reader
            .entry(control.session, view.message_id)
            .await
            .map_err(kernel_error)?;
        let EntryPayload::User { document, .. } = &entry.payload else {
            return Err(AppError::Config(
                "operation requires a real user input, not a tool result or notification".into(),
            ));
        };
        let text = document
            .0
            .iter()
            .filter_map(|node| match node {
                ComposerNode::Text { text } => Some(text.as_str()),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        if !text.contains(quote.trim()) {
            return Err(AppError::Config(
                "the authorizing quotation is not in the current user message".into(),
            ));
        }
        Ok(view.message_id.get())
    }

    /// Idempotent root for one authenticated channel principal. It has a
    /// private workspace identity and memory root, not the operator's history
    /// or persona. Only explicitly granted project access uses the source cwd;
    /// parent permissions and ceilings remain independent upper bounds.
    /// Policy changes use a new scope identity instead of mutating old grants.
    pub fn ensure_channel_session<'a>(
        &'a self,
        source_id: i64,
        scope_key: &'a str,
        authority: agena_domain::ChannelAuthority,
    ) -> futures_util::future::BoxFuture<'a, Result<i64, AppError>> {
        Box::pin(self.ensure_channel_session_boxed(source_id, scope_key, authority))
    }

    async fn ensure_channel_session_boxed(
        &self,
        source_id: i64,
        scope_key: &str,
        authority: agena_domain::ChannelAuthority,
    ) -> Result<i64, AppError> {
        let source = self.get_session(source_id).await?;
        if source.is_subagent() {
            return Err(AppError::Config(
                "subagents cannot own channel connections".into(),
            ));
        }
        self.channel_verifier
            .get()
            .ok_or_else(|| AppError::Config("channel authorization unavailable".into()))?
            .authorize(&authority)
            .await
            .map_err(AppError::Config)?;
        let private_root = authority.memory_workspace_root.clone();
        let directory = private_root.clone();
        tokio::task::spawn_blocking(move || agena_storage_layout::secure_directory(&directory))
            .await
            .map_err(|e| AppError::Config(e.to_string()))?
            .map_err(|e| AppError::Config(e.to_string()))?;
        // A source administrator of a global Bot must use the global
        // execution defaults too, not the server's current project profile.
        let global = authority.source_admin && source.workspace_id.is_none();
        let workspace = if global {
            None
        } else {
            Some(
                self.kernel_runtime
                    .workspaces
                    .ensure_id(&private_root.to_string_lossy())
                    .await
                    .map_err(|e| AppError::Config(e.to_string()))?,
            )
        };
        let original = self
            .kernel()
            .reader
            .configuration(session_id(source_id)?)
            .await
            .map_err(kernel_error)?;
        let mut denied = source.execution.capability_denied_tool_names.clone();
        if !authority.source_admin {
            denied.insert("bot.connections".into());
        }
        let root = if authority.source_admin {
            source
                .effective_workspace_root()
                .map(|root| root.to_path_buf())
                .unwrap_or(private_root.clone())
        } else if authority.grant.source_workspace {
            self.session_workspace_root(source_id).await?
        } else {
            private_root
        };
        let prompts = super::session_prompt::request_system_layer(Some(
            super::session_prompt::CHANNEL_SYSTEM_PROMPT,
        ))
        .unwrap_or_default();
        // A channel conversation inherited by a Bot stays owned by that Bot, so
        // archiving the Bot freezes this transcript too and the Bot sidebar can
        // group it under the room it serves. The source's own owner (if any) is
        // the only evidence of that, so it is copied rather than inferred.
        let owner = original
            .owner
            .clone()
            .map(|owner| agena_domain::SessionOwner {
                scope_key: Some(scope_key.to_owned()),
                surface: agena_domain::SessionSurface::from(authority.kind),
                ..owner
            });
        let title = match &owner {
            Some(owner) => format!("{} ({})", authority.resource, owner.surface.as_str()),
            None => format!("{} conversation", authority.resource),
        };
        let mut permission = source.execution.effective_permission.clone();
        let mut ceiling = if original.permission_ceiling.is_empty() {
            permission.clone()
        } else {
            original.permission_ceiling.clone()
        };
        let mut layers = super::permission_config::delegated_permission_ceiling_layers(
            &original,
            &permission,
            &ceiling,
            Vec::new(),
        )?;
        // Source plugin restrictions are carried by the verified sender's live
        // authority. The transcript configuration holds the other ceilings.
        permission.plugins.clear();
        ceiling.plugins.clear();
        for layer in &mut layers {
            layer.plugins.clear();
        }
        let mut configuration = SessionConfiguration {
            prompts,
            permission,
            permission_ceiling: ceiling,
            permission_ceiling_layers: layers,
            capability_denied_tool_names: denied,
            channel_authority: Some(authority),
            owner,
            effective_workspace_root: (!global).then_some(root),
            ..Default::default()
        };
        let inherits_bot_profile = self.inherited_bot_profile(&configuration).await?.is_some();
        if inherits_bot_profile {
            configuration.selection_defaults = source.execution.selection.clone();
            let state = if workspace.is_some() {
                self.state.load_full()
            } else {
                self.global_state.load_full()
            };
            if let Ok(profile) = self.conversation_profile(&configuration, &state).await
                && let agena_domain::AgentRuntimeConfig::Acp { agent, options, .. } =
                    profile.definition.runtime
            {
                self.resolve_external_agent(&agent)?;
                configuration.external_agent = Some(agent);
                configuration.external_agent_selection = options;
            }
        }
        self.validate_session_permission_configuration(workspace, &configuration)
            .await?;
        let command = request_key("channel-principal-session", scope_key);
        let session = persist(|| async {
            match workspace {
                Some(workspace) => {
                    self.kernel()
                        .sessions
                        .create_configured(command, workspace, title.clone(), configuration.clone())
                        .await
                }
                None => {
                    self.kernel()
                        .sessions
                        .create_global(command, title.clone(), configuration.clone())
                        .await
                }
            }
        })
        .await
        .map_err(kernel_error)?
        .value
        .id;
        if !inherits_bot_profile {
            self.update_session_selection(
                session.get(),
                self.options_for_selection(&source.execution.selection)?,
            )
            .await?;
        }
        Ok(session.get())
    }

    /// Submit through the ordinary hooks, permissions, kernel and supervisor.
    /// The stable delivery key protects a lost submit acknowledgement.
    ///
    /// `author`/`origin` are the host-verified identity of the external
    /// message. They are stored with the entry so the model can be told who
    /// spoke and where, and so a later reader never has to guess.
    pub fn submit_managed_message(
        &self,
        id: i64,
        delivery_key: String,
        text: String,
        author: Option<agena_domain::MessageAuthor>,
        origin: Option<agena_domain::MessageOrigin>,
    ) -> futures_util::future::BoxFuture<'_, Result<crate::SessionExecutionCommandOutcome, AppError>>
    {
        Box::pin(self.submit_managed_message_boxed(id, delivery_key, text, author, origin))
    }

    async fn submit_managed_message_boxed(
        &self,
        id: i64,
        delivery_key: String,
        text: String,
        author: Option<agena_domain::MessageAuthor>,
        origin: Option<agena_domain::MessageOrigin>,
    ) -> Result<crate::SessionExecutionCommandOutcome, AppError> {
        self.submit_managed_document(
            id,
            delivery_key,
            ComposerDocument(vec![ComposerNode::Text { text }]),
            author,
            origin,
        )
        .await
    }

    /// Submit a full composer document through the same admission path.
    ///
    /// This is the entry point a chat adapter uses when the message is not
    /// plain text: the document may carry attachments and inline-UI activity
    /// nodes, and the host still owns hooks, permissions, the kernel and the
    /// supervisor exactly as it does for a text-only message.
    pub fn submit_managed_document(
        &self,
        id: i64,
        delivery_key: String,
        document: ComposerDocument,
        author: Option<agena_domain::MessageAuthor>,
        origin: Option<agena_domain::MessageOrigin>,
    ) -> futures_util::future::BoxFuture<'_, Result<crate::SessionExecutionCommandOutcome, AppError>>
    {
        Box::pin(self.submit_managed_document_boxed(id, delivery_key, document, author, origin))
    }

    async fn submit_managed_document_boxed(
        &self,
        id: i64,
        delivery_key: String,
        document: ComposerDocument,
        author: Option<agena_domain::MessageAuthor>,
        origin: Option<agena_domain::MessageOrigin>,
    ) -> Result<crate::SessionExecutionCommandOutcome, AppError> {
        let metadata = self
            .kernel()
            .reader
            .metadata(session_id(id)?)
            .await
            .map_err(kernel_error)?;
        let options = self
            .options_for_session(
                session_id(id)?,
                &metadata.selection.clone().unwrap_or_default(),
            )
            .await?;
        // An empty key must stay absent so a caller that cannot supply a
        // stable delivery identity is not silently deduplicated.
        let request = crate::SessionUserRunRequest::new(id, options, document)
            .with_identity(author, origin)
            .with_idempotency_key(delivery_key);
        self.submit(request).await
    }
}
