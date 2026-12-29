//! Session/workspace operations. Previously located in
//! `agena-tui-backend/src/backend_session.rs` and `backend_workspace.rs`
//! (session-facing subset) plus the shared helpers from
//! `backend_plugins.rs` (`resolve_workspace_resource`, `current_workspace_id`,
//! `list_sessions_query`, `resolve_session_root`).

use std::collections::HashSet;

use agena_api::part::PartResource;
use agena_api::queries::ListSessionsParams;
use agena_api::resource::{
    PermissionReply, RunOptions, SessionExecutionResource, SessionOverviewResource,
    SessionResource, UserInputReply, WorkspaceResource,
};
use agena_domain::{CancellationOutcome, ComposerDocument, ExecutionId, PermissionConfig};
use agena_runtime::{SessionForkRequest, SessionRewindRequest};

use crate::dto::{
    CursorPaginationQuery, SearchPaginationQuery, SessionCreateRequest, SessionHierarchyRequest,
    SessionListQuery, WorkspacePathRequest, WorkspaceResolveRequest,
};
use crate::service::sessions::session_resource_from_kernel_summary;
use crate::{Application, ApplicationError};

mod external_agent_plan;

impl Application {
    /// Reads the active execution plan state for a session.
    pub async fn session_plan(
        &self,
        session_id: i64,
    ) -> Result<agena_plugin_host::PluginToolInvokeResponse, ApplicationError> {
        let id = crate::kernel_session_id(session_id)?;
        let config = self
            .session_kernel()?
            .reader
            .configuration(id)
            .await
            .map_err(crate::kernel_error)?;
        if let Some(agent) = config.external_agent.clone()
            && !config.external_agent_state.plans.is_empty()
        {
            return Ok(external_agent_plan::response(
                agent,
                &config.external_agent_state.plans,
            ));
        }
        drop(config);
        self.invoke_plugin_tool(
            "agena.plan",
            "get",
            serde_json::json!({"view": "full"}),
            Some(session_id),
        )
        .await
    }

    /// Ensures the default active bot session exists and returns its binding.
    pub async fn ensure_bot_session(&self) -> Result<agena_api::bot::BotSession, ApplicationError> {
        let profile = self
            .session_execution_services()?
            .commands
            .ensure_default_bot_profile()
            .await
            .map_err(|e| ApplicationError::from_failure(e.failure))?;
        let session = self
            .session_execution_services()?
            .commands
            .ensure_named_bot_session(profile.id)
            .await
            .map_err(|e| ApplicationError::from_failure(e.failure))?;
        Ok(session)
    }
    /// Lists configured bot profiles, optionally including archived bots.
    pub async fn list_bots(
        &self,
        include_archived: bool,
    ) -> Result<agena_assistant::bot::BotList, ApplicationError> {
        self.session_execution_services()?
            .commands
            .list_bots(include_archived)
            .await
            .map_err(|e| ApplicationError::from_failure(e.failure))
    }
    /// Creates a new bot profile.
    pub async fn create_bot(
        &self,
        create: agena_assistant::bot::BotCreate,
    ) -> Result<agena_assistant::bot::BotProfile, ApplicationError> {
        self.session_execution_services()?
            .commands
            .create_bot(create)
            .await
            .map_err(|e| ApplicationError::from_failure(e.failure))
    }
    /// Fetches a single bot profile by identifier.
    pub async fn get_bot(
        &self,
        id: uuid::Uuid,
    ) -> Result<agena_assistant::bot::BotProfile, ApplicationError> {
        self.session_execution_services()?
            .commands
            .get_bot(id)
            .await
            .map_err(|e| ApplicationError::from_failure(e.failure))
    }
    /// Updates an existing bot profile.
    pub async fn update_bot(
        &self,
        id: uuid::Uuid,
        update: agena_assistant::bot::BotUpdate,
    ) -> Result<agena_assistant::bot::BotProfile, ApplicationError> {
        self.session_execution_services()?
            .commands
            .update_bot(id, update)
            .await
            .map_err(|e| ApplicationError::from_failure(e.failure))
    }
    /// Archives or unarchives a bot profile.
    pub async fn archive_bot(
        &self,
        id: uuid::Uuid,
        archive: agena_assistant::bot::BotArchive,
    ) -> Result<agena_assistant::bot::BotProfile, ApplicationError> {
        self.session_execution_services()?
            .commands
            .archive_bot(id, archive)
            .await
            .map_err(|e| ApplicationError::from_failure(e.failure))
    }
    /// Start a new conversation for a Bot instead of reopening its latest one.
    pub async fn create_bot_conversation(
        &self,
        id: uuid::Uuid,
        title: Option<String>,
    ) -> Result<agena_assistant::bot::BotSession, ApplicationError> {
        self.session_execution_services()?
            .commands
            .create_bot_conversation(id, title)
            .await
            .map_err(|e| ApplicationError::from_failure(e.failure))
    }
    /// Ensures a named bot's local session exists and returns its binding.
    pub async fn ensure_named_bot_session(
        &self,
        id: uuid::Uuid,
    ) -> Result<agena_assistant::bot::BotSession, ApplicationError> {
        self.session_execution_services()?
            .commands
            .ensure_named_bot_session(id)
            .await
            .map_err(|e| ApplicationError::from_failure(e.failure))
    }
    /// Ensures the default bot profile exists in storage.
    pub async fn ensure_default_bot_profile(
        &self,
    ) -> Result<agena_assistant::bot::BotProfile, ApplicationError> {
        self.session_execution_services()?
            .commands
            .ensure_default_bot_profile()
            .await
            .map_err(|e| ApplicationError::from_failure(e.failure))
    }
    /// Build the default server home view: durable favorites plus every
    /// session needing attention, every running session, then a bounded recent
    /// tail. Favorites intentionally overlap the execution-state buckets.
    pub async fn session_overview(
        &self,
        workspace_id: Option<i64>,
        recent_limit: u64,
    ) -> Result<SessionOverviewResource, ApplicationError> {
        let workspace_id = match workspace_id {
            Some(workspace_id) => workspace_id,
            None => self.current_workspace_id().await?,
        };
        let recent_limit = recent_limit.clamp(1, 200) as usize;
        let summaries = self
            .session_kernel()?
            .reader
            .overview_summaries(workspace_id, recent_limit)
            .await
            .map_err(crate::kernel_error)?;
        let mut attention = Vec::new();
        let mut running = Vec::new();
        let mut recent = Vec::new();
        let mut favorites = Vec::new();
        for summary in summaries.iter() {
            let session = session_resource_from_kernel_summary(summary)?;
            if session.favorite {
                favorites.push(session.clone());
            }
            if session.state.is_attention() {
                attention.push(session);
            } else if session.state.is_running()
                || matches!(session.state, agena_api::resource::SessionState::Creating)
            {
                running.push(session);
            } else if recent.len() < recent_limit {
                recent.push(session);
            }
        }
        attention
            .sort_by_key(|session| std::cmp::Reverse(session_attention_priority(&session.state)));
        Ok(SessionOverviewResource {
            favorites,
            attention,
            running,
            recent,
            generated_at: chrono::Utc::now(),
        })
    }

    /// Returns the lineage tree of parent and child sessions for a session.
    pub async fn session_tree(
        &self,
        root_id: i64,
    ) -> Result<Vec<SessionResource>, ApplicationError> {
        self.session_execution_services()?
            .queries
            .list_session_tree(root_id)
            .await
            .map_err(|error| ApplicationError::from_failure(*error.failure))?
            .iter()
            .map(session_resource_from_kernel_summary)
            .collect()
    }

    /// Lists direct child sessions forked from a parent session.
    pub async fn list_child_sessions(
        &self,
        parent_id: i64,
    ) -> Result<Vec<SessionResource>, ApplicationError> {
        let workspace_id = self.current_workspace_id().await?;
        self.list_sessions_query(ListSessionsParams {
            cursor: None,
            limit: Some(200),
            workspace_id: Some(workspace_id),
            parent_id: Some(parent_id),
            roots: false,
            exclude_subagents: false,
            search: None,
            ..Default::default()
        })
        .await
        .map_err(|error| {
            ApplicationError::internal(format!("failed to list child sessions: {error}"))
        })
    }

    async fn get_session(
        &self,
        session_id: i64,
    ) -> Result<Option<SessionResource>, ApplicationError> {
        self.service()
            .get_session(session_id)
            .await
            .map_err(|error| {
                ApplicationError::internal(format!("failed to fetch session: {error}"))
            })
    }

    /// Lists all sessions in the subtree rooted at a session.
    pub async fn list_session_subtree(
        &self,
        session_id: i64,
    ) -> Result<Vec<SessionResource>, ApplicationError> {
        let root = self.resolve_session_root(session_id).await?;
        let mut items = vec![root.clone()];
        let mut seen = HashSet::from([root.id]);
        let mut stack = vec![root.id];

        while let Some(parent_id) = stack.pop() {
            let children = self
                .list_sessions_query(ListSessionsParams {
                    cursor: None,
                    limit: Some(200),
                    workspace_id: root.workspace_id,
                    parent_id: Some(parent_id),
                    roots: false,
                    exclude_subagents: false,
                    search: None,
                    ..Default::default()
                })
                .await
                .map_err(|error| {
                    ApplicationError::internal(format!(
                        "failed to list subtree children for session {parent_id}: {error}"
                    ))
                })?;
            for child in children {
                if seen.insert(child.id) {
                    stack.push(child.id);
                    items.push(child);
                }
            }
        }

        Ok(items)
    }

    /// Lists timeline-ordered transcript parts for a session.
    pub async fn list_session_timeline_parts(
        &self,
        session_id: i64,
        limit: u64,
    ) -> Result<Vec<PartResource>, ApplicationError> {
        Ok(self
            .read_parts(agena_api::queries::ReadPartsParams {
                session_id,
                limit: Some(limit.clamp(1, 256)),
                ..Default::default()
            })
            .await?
            .parts)
    }

    /// Shared read-back: project a session's execution resource after a
    /// command or for a state query. Every session command method reads back
    /// through this single helper instead of re-assembling the runtime
    /// services per call (this absorbed the old
    /// `session::session_execution_resource` free-function passthrough).
    pub async fn session_execution_resource(
        &self,
        session_id: i64,
    ) -> Result<SessionExecutionResource, ApplicationError> {
        let session_services = self.session_execution_services()?;
        let resource = self
            .service()
            .session_execution_resource(
                session_services.execution_control.as_ref(),
                session_services.queries.as_ref(),
                session_id,
            )
            .await?;
        self.render_execution_parts(resource, session_id).await
    }

    /// Observe the exact accepted attempt without following a retry or using
    /// the session's aggregate busy/idle state as a completion signal.
    pub async fn execution_attempt(
        &self,
        session_id: i64,
        execution_id: uuid::Uuid,
        attempt_generation: i64,
    ) -> Result<agena_api::resource::ExecutionAttemptResource, ApplicationError> {
        let generation = agena_domain::session_kernel::AttemptGeneration::try_from(
            attempt_generation,
        )
        .map_err(|_| ApplicationError::bad_request("attempt_generation must be positive"))?;
        let attempt = self
            .session_execution_services()?
            .execution_control
            .execution_attempt(
                session_id,
                agena_domain::ExecutionId(execution_id),
                generation,
            )
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))?
            .ok_or_else(|| ApplicationError::not_found("The execution attempt was not found."))?;
        Ok(agena_api::resource::ExecutionAttemptResource {
            session_id: attempt.session_id,
            execution_id: attempt.execution_id.0,
            message_id: attempt.message_id.get(),
            attempt_generation: attempt.attempt_generation.get(),
            current_attempt_generation: attempt.current_attempt_generation.get(),
            phase: attempt.phase,
            settlement: attempt.settlement,
            kernel_epoch: attempt.kernel_epoch.0,
            owner_epoch: attempt.owner_epoch.map(|epoch| epoch.0),
        })
    }

    /// Bounded execution/status projection. Transcript history is fetched via
    /// the dedicated cursor-paged parts/transcript endpoints.
    pub async fn session_execution_shell(
        &self,
        session_id: i64,
    ) -> Result<SessionExecutionResource, ApplicationError> {
        let session_services = self.session_execution_services()?;
        let resource = self
            .service()
            .session_execution_resource_without_parts(
                session_services.execution_control.as_ref(),
                session_services.queries.as_ref(),
                session_id,
            )
            .await?;
        self.render_execution_parts(resource, session_id).await
    }

    async fn render_execution_parts(
        &self,
        mut resource: SessionExecutionResource,
        session_id: i64,
    ) -> Result<SessionExecutionResource, ApplicationError> {
        if resource
            .session
            .state
            .pending_interactive_requests()
            .iter()
            .any(|request| request.session_id == session_id)
        {
            // Attention and transcript travel independently. Include the real
            // operation owners even in a status shell, so clients never have
            // to fabricate a tool call while waiting for the transcript page.
            let controls = self
                .read_parts(agena_api::queries::ReadPartsParams {
                    session_id,
                    limit: Some(128),
                    ..Default::default()
                })
                .await?;
            for part in controls.parts {
                if let Some(existing) = resource
                    .parts
                    .iter_mut()
                    .find(|old| old.part_id == part.part_id)
                {
                    *existing = part;
                } else {
                    resource.parts.push(part);
                }
            }
            resource
                .parts
                .sort_unstable_by_key(|part| (part.created_at_ms, part.run_id, part.part_id));
        }
        self.render_transcript_presentations(&mut resource.parts)
            .await;
        Ok(resource)
    }

    /// Lists scheduled jobs associated with a session.
    pub async fn list_session_schedules(
        &self,
        session_id: i64,
    ) -> Result<Vec<agena_api::resource::ScheduledJobResource>, ApplicationError> {
        let mut jobs = self
            .session_execution_services()?
            .execution_control
            .list_session_schedules(session_id)
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))?;
        crate::service::sort_jobs_for_display(&mut jobs);
        Ok(jobs
            .into_iter()
            .map(crate::service::scheduled_job_resource)
            .collect())
    }

    /// Pauses or resumes a session schedule.
    pub async fn set_session_schedule_paused(
        &self,
        session_id: i64,
        schedule_id: uuid::Uuid,
        paused: bool,
    ) -> Result<agena_api::resource::ScheduledJobResource, ApplicationError> {
        self.session_execution_services()?
            .execution_control
            .set_session_schedule_paused(session_id, schedule_id, paused)
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))?
            .map(crate::service::scheduled_job_resource)
            .ok_or_else(|| ApplicationError::not_found("The schedule was not found."))
    }

    /// Deletes a session schedule.
    pub async fn delete_session_schedule(
        &self,
        session_id: i64,
        schedule_id: uuid::Uuid,
    ) -> Result<(), ApplicationError> {
        if !self
            .session_execution_services()?
            .execution_control
            .delete_session_schedule(session_id, schedule_id)
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))?
        {
            return Err(ApplicationError::not_found("The schedule was not found."));
        }
        Ok(())
    }

    /// Updates a session's permission mode.
    pub async fn set_session_permission(
        &self,
        session_id: i64,
        permission: PermissionConfig,
    ) -> Result<SessionExecutionResource, ApplicationError> {
        let outcome = self
            .session_execution_services()?
            .commands
            .set_session_permission(session_id, permission)
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))?;
        session_command_resource(outcome, self.session_execution_resource(outcome.session_id)).await
    }

    /// Assigns a named permission profile to a session.
    pub async fn set_session_permission_profile(
        &self,
        session_id: i64,
        profile: Option<String>,
    ) -> Result<SessionExecutionResource, ApplicationError> {
        let outcome = self
            .session_execution_services()?
            .commands
            .set_session_permission_profile(session_id, profile)
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))?;
        session_command_resource(outcome, self.session_execution_resource(outcome.session_id)).await
    }

    /// Rewinds a session to an earlier message checkpoint, optionally restoring files.
    pub async fn rewind_session_to_message(
        &self,
        session_id: i64,
        at_message_id: i64,
        mode: agena_domain::RewindMode,
    ) -> Result<SessionExecutionResource, ApplicationError> {
        let expected_version = self
            .get_session(session_id)
            .await?
            .ok_or_else(|| ApplicationError::internal(format!("session not found: {session_id}")))?
            .version;
        let session_services = self.session_execution_services()?;
        let outcome = session_services
            .commands
            .rewind_session(SessionRewindRequest {
                session_id,
                at_message_id,
                mode,
                restore_files: false,
                expected_version: Some(expected_version),
            })
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))?;
        session_command_resource(outcome, self.session_execution_resource(outcome.session_id)).await
    }

    // ── Unified session command family ────────────────────────────────────
    // The terminal, JSON-RPC dispatch, and REST handlers all drive these
    // Application methods. Each one is the same "assemble request → call the
    // runtime command trait → read back the execution projection" sequence, so
    // transports keep only their own wire adaptation (request/response shape
    // and error mapping) and never re-assemble the runtime services.

    /// Submit a user document (composer message) as a run and read back the
    /// resulting execution state.
    pub async fn submit_user_run(
        &self,
        session_id: i64,
        document: ComposerDocument,
        options: RunOptions,
    ) -> Result<SessionExecutionResource, ApplicationError> {
        let request =
            crate::session::session_user_run_request(self, session_id, options, document).await?;
        let outcome = self
            .session_execution_services()?
            .commands
            .submit_user_run(request)
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))?;
        session_command_resource(outcome, self.session_execution_resource(outcome.session_id)).await
    }

    /// Delivers mid-run steering input to an active native or external-agent session
    /// (falling back to a normal turn when the session is idle) and returns the
    /// updated execution projection.
    pub async fn steer_input(
        &self,
        session_id: i64,
        document: ComposerDocument,
    ) -> Result<SessionExecutionResource, ApplicationError> {
        crate::session::validate_input_document(&document)?;
        self.session_execution_services()?
            .commands
            .steer_input(session_id, document)
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))?;
        self.session_execution_resource(session_id).await
    }

    /// Sends a steering instruction to an active external agent session.
    pub async fn steer_external_agent(
        &self,
        session_id: i64,
        text: String,
    ) -> Result<(), ApplicationError> {
        if self
            .session_execution_shell(session_id)
            .await?
            .session
            .external_agent
            .is_none()
        {
            return Err(ApplicationError::bad_request(
                "Select an external agent session.",
            ));
        }
        let document = ComposerDocument(vec![agena_domain::ComposerNode::Text { text }]);
        crate::session::validate_input_document(&document)?;
        self.session_execution_services()?
            .commands
            .steer_input(session_id, document)
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))
    }

    /// Continue an existing session with the given run options.
    pub async fn continue_session(
        &self,
        session_id: i64,
        options: RunOptions,
    ) -> Result<SessionExecutionResource, ApplicationError> {
        let request = crate::session::session_execution_request(self, session_id, options).await?;
        let outcome = self
            .session_execution_services()?
            .commands
            .continue_session(request)
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))?;
        session_command_resource(outcome, self.session_execution_resource(outcome.session_id)).await
    }

    /// Compact an existing session with the given run options.
    pub async fn compact_session(
        &self,
        session_id: i64,
        options: RunOptions,
    ) -> Result<SessionExecutionResource, ApplicationError> {
        let request = crate::session::session_execution_request(self, session_id, options).await?;
        let outcome = self
            .session_execution_services()?
            .commands
            .compact_session(request)
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))?;
        session_command_resource(outcome, self.session_execution_resource(outcome.session_id)).await
    }

    /// Reply to a pending permission request.
    pub async fn reply_permission(
        &self,
        session_id: i64,
        options: RunOptions,
        reply: PermissionReply,
        source: Option<String>,
    ) -> Result<SessionExecutionResource, ApplicationError> {
        let request = crate::session::session_permission_reply_request(
            self, session_id, options, reply, source,
        )
        .await?;
        let outcome = self
            .session_execution_services()?
            .commands
            .reply_permission(request)
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))?;
        session_command_resource(outcome, self.session_execution_resource(outcome.session_id)).await
    }

    /// Reply to a pending interactive user-input request.
    pub async fn reply_user_input(
        &self,
        session_id: i64,
        options: RunOptions,
        reply: UserInputReply,
    ) -> Result<SessionExecutionResource, ApplicationError> {
        let request =
            crate::session::session_user_input_reply_request(self, session_id, options, reply)
                .await?;
        let outcome = self
            .session_execution_services()?
            .commands
            .reply_user_input(request)
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))?;
        session_command_resource(outcome, self.session_execution_resource(outcome.session_id)).await
    }

    /// Clone a session's full history into a new child session.
    pub async fn fork_session(
        &self,
        session_id: i64,
        at_message_id: Option<i64>,
        title: Option<String>,
        conversation_mode: Option<agena_domain::ConversationMode>,
        expected_version: Option<i64>,
    ) -> Result<SessionExecutionResource, ApplicationError> {
        if conversation_mode == Some(agena_domain::ConversationMode::Btw) {
            return Err(ApplicationError::bad_request(
                "Use the BTW endpoint to start a temporary question.",
            ));
        }
        let outcome = self
            .session_execution_services()?
            .commands
            .fork_session(SessionForkRequest {
                conversation_mode,
                session_id,
                at_message_id,
                title,
                expected_version,
            })
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))?;
        session_command_resource(outcome, self.session_execution_resource(outcome.session_id)).await
    }

    /// Fetches a queued user message payload for editing.
    pub async fn queued_message_for_edit(
        &self,
        session_id: i64,
        execution: ExecutionId,
    ) -> Result<agena_api::resource::QueuedMessageEditResource, ApplicationError> {
        let session = crate::kernel_session_id(session_id)?;
        let kernel = self.session_kernel()?;
        let view = kernel
            .reader
            .execution(session, execution)
            .await
            .map_err(crate::kernel_error)?;
        let entry = kernel
            .reader
            .entry(session, view.message_id)
            .await
            .map_err(crate::kernel_error)?;
        if view.phase != agena_storage::kernel::ExecutionPhase::Queued || entry.execution_started {
            return Err(ApplicationError::conflict(
                "The message has already started or been removed.",
            ));
        }
        let agena_storage::kernel::EntryPayload::User { document, .. } = &entry.payload else {
            return Err(ApplicationError::bad_request(
                "The queued input is not a user message.",
            ));
        };
        Ok(agena_api::resource::QueuedMessageEditResource {
            execution_id: execution.0,
            message_id: view.message_id.get(),
            revision: entry.revision.get(),
            document: document.clone(),
        })
    }

    /// Edits the text or attachments of a queued user message.
    pub async fn edit_queued_message(
        &self,
        request: agena_runtime::session::SessionQueuedMessageEditRequest,
    ) -> Result<SessionExecutionResource, ApplicationError> {
        let session_id = request.session_id;
        crate::session::validate_session_input(&request.document, self.service().is_acp_scope())?;
        self.session_execution_services()?
            .commands
            .edit_queued_message(request)
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))?;
        self.session_execution_resource(session_id).await
    }

    /// Removes a queued user message from a session's queue.
    pub async fn delete_queued_message(
        &self,
        request: agena_domain::CommandId,
        session_id: i64,
        execution: ExecutionId,
    ) -> Result<SessionExecutionResource, ApplicationError> {
        self.session_kernel()?
            .sessions
            .cancel_queued(request, crate::kernel_session_id(session_id)?, execution)
            .await
            .map_err(crate::kernel_error)?;
        self.session_execution_resource(session_id).await
    }

    /// Atomically remove unclaimed input and return its original document for
    /// optional editing. A racing claim returns a conflict without cancellation.
    pub async fn take_queued_message(
        &self,
        request: agena_domain::CommandId,
        session_id: i64,
        execution: ExecutionId,
    ) -> Result<agena_domain::ComposerDocument, ApplicationError> {
        let session = crate::kernel_session_id(session_id)?;
        let kernel = self.session_kernel()?;
        let view = kernel
            .reader
            .execution(session, execution)
            .await
            .map_err(crate::kernel_error)?;
        let entry = kernel
            .reader
            .entry(session, view.message_id)
            .await
            .map_err(crate::kernel_error)?;
        let agena_storage::kernel::EntryPayload::User { document, .. } = &entry.payload else {
            return Err(ApplicationError::bad_request(
                "The queued input is not a user message.",
            ));
        };
        kernel
            .sessions
            .cancel_queued(request, session, execution)
            .await
            .map_err(crate::kernel_error)?;
        Ok(document.clone())
    }

    /// Atomically removes an unclaimed queued user message and immediately
    /// delivers it as mid-run steering input (for both native and external-agent
    /// sessions), falling back to a normal turn if the active run finished in
    /// the meantime.
    pub async fn steer_queued_message(
        &self,
        request: agena_domain::CommandId,
        session_id: i64,
        execution: ExecutionId,
    ) -> Result<SessionExecutionResource, ApplicationError> {
        let session = crate::kernel_session_id(session_id)?;
        let kernel = self.session_kernel()?;
        let view = kernel
            .reader
            .execution(session, execution)
            .await
            .map_err(crate::kernel_error)?;
        let entry = kernel
            .reader
            .entry(session, view.message_id)
            .await
            .map_err(crate::kernel_error)?;
        let agena_storage::kernel::EntryPayload::User { document, .. } = &entry.payload else {
            return Err(ApplicationError::bad_request(
                "The queued input is not a user message.",
            ));
        };
        let document = document.clone();
        crate::session::validate_input_document(&document)?;
        let commands = self.session_execution_services()?.commands.clone();
        kernel
            .sessions
            .cancel_queued(request, session, execution)
            .await
            .map_err(crate::kernel_error)?;
        commands
            .steer_input(session_id, document)
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))?;
        self.session_execution_resource(session_id).await
    }

    /// Pauses or resumes automatic draining of a session's message queue.
    pub async fn set_message_queue_paused(
        &self,
        session_id: i64,
        paused: bool,
    ) -> Result<SessionExecutionResource, ApplicationError> {
        self.session_execution_services()?
            .execution_control
            .set_message_queue_paused(session_id, paused)
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))?;
        self.session_execution_resource(session_id).await
    }

    /// Clears all pending messages from a session's message queue.
    pub async fn clear_message_queue(
        &self,
        request: agena_domain::CommandId,
        session_id: i64,
    ) -> Result<SessionExecutionResource, ApplicationError> {
        self.session_kernel()?
            .sessions
            .clear_queued(request, crate::kernel_session_id(session_id)?)
            .await
            .map_err(crate::kernel_error)?;
        self.session_execution_resource(session_id).await
    }

    /// Cancel the active run of `session_id`.
    pub async fn cancel_run(
        &self,
        session_id: i64,
        execution_id: Option<ExecutionId>,
    ) -> Result<CancellationOutcome, ApplicationError> {
        let control = &self.session_execution_services()?.execution_control;
        match execution_id {
            Some(execution_id) => control
                .cancel_execution_with_outcome(session_id, execution_id)
                .await
                .map_err(|error| ApplicationError::from_failure(error.failure)),
            None => control
                .cancel_session_with_outcome(session_id)
                .await
                .map_err(|error| ApplicationError::from_failure(error.failure)),
        }
    }

    /// Generation-checked cancellation. Unlike session stop, this affects
    /// only the accepted attempt and leaves unrelated queued work alone.
    pub async fn cancel_execution_attempt(
        &self,
        session_id: i64,
        execution_id: uuid::Uuid,
        attempt_generation: i64,
    ) -> Result<CancellationOutcome, ApplicationError> {
        let generation = agena_domain::session_kernel::AttemptGeneration::try_from(
            attempt_generation,
        )
        .map_err(|_| ApplicationError::bad_request("attempt_generation must be positive"))?;
        self.session_execution_services()?
            .execution_control
            .cancel_execution_attempt_with_outcome(
                session_id,
                ExecutionId(execution_id),
                generation,
            )
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))
    }

    /// Durable, idempotent acknowledgement that an interactive user-input
    /// request has been shown to the user.
    pub async fn mark_interactive_request_presented(
        &self,
        session_id: i64,
        request_id: String,
    ) -> Result<SessionExecutionResource, ApplicationError> {
        let outcome = self
            .session_execution_services()?
            .commands
            .mark_interactive_request_presented(session_id, request_id)
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))?;
        session_command_resource(outcome, self.session_execution_resource(outcome.session_id)).await
    }

    /// Update the session's selected model/options without starting a run.
    pub async fn update_session_selection(
        &self,
        session_id: i64,
        options: RunOptions,
    ) -> Result<SessionExecutionResource, ApplicationError> {
        if options.model.is_none()
            && options.thinking_mode.is_none()
            && options.speed_mode.is_none()
            && options.verbosity.is_none()
            && options.parallel_tool_calls.is_none()
        {
            let outcome = self
                .session_execution_services()?
                .commands
                .clear_session_selection(session_id)
                .await
                .map_err(|error| ApplicationError::from_failure(error.failure))?;
            return session_command_resource(
                outcome,
                self.session_execution_resource(outcome.session_id),
            )
            .await;
        }
        let options =
            crate::session::resolve_session_run_options(self, session_id, options).await?;
        let outcome = self
            .session_execution_services()?
            .commands
            .update_session_selection(session_id, options)
            .await
            .map_err(|error| ApplicationError::from_failure(error.failure))?;
        session_command_resource(outcome, self.session_execution_resource(outcome.session_id)).await
    }

    /// Lists sessions belonging to a specific workspace.
    pub async fn list_workspace_sessions(
        &self,
        roots_only: bool,
    ) -> Result<Vec<SessionResource>, ApplicationError> {
        let workspace_id = self.current_workspace_id().await?;
        self.list_sessions_query(ListSessionsParams {
            cursor: None,
            limit: Some(200),
            workspace_id: Some(workspace_id),
            parent_id: None,
            roots: roots_only,
            exclude_subagents: true,
            search: None,
            ..Default::default()
        })
        .await
        .map_err(|error| {
            ApplicationError::internal(format!("failed to list workspace sessions: {error}"))
        })
    }

    /// Creates a new session with the requested configuration.
    pub async fn create_session(
        &self,
        title: String,
        parent_id: Option<i64>,
    ) -> Result<SessionResource, ApplicationError> {
        let workspace = self
            .resolve_workspace_resource(true)
            .await
            .map_err(|error| {
                ApplicationError::internal(format!(
                    "failed to resolve workspace for terminal UI: {error}"
                ))
            })?;

        self.service()
            .create_session(SessionCreateRequest {
                workspace_id: workspace.id,
                session: SessionHierarchyRequest {
                    external_agent: None,
                    title,
                    parent_id,
                    auto_title: false,
                    prompts: None,
                    profile: None,
                },
            })
            .await
            .map_err(|error| {
                ApplicationError::internal(format!("failed to create session: {error}"))
            })
    }

    /// Updates the display title of a session.
    pub async fn rename_session(
        &self,
        session_id: i64,
        title: String,
    ) -> Result<SessionResource, ApplicationError> {
        let existing = self
            .get_session(session_id)
            .await
            .map_err(|error| {
                ApplicationError::internal(format!("failed to load session before rename: {error}"))
            })?
            .ok_or_else(|| {
                ApplicationError::internal(format!("session not found: {session_id}"))
            })?;

        self.service()
            .assert_session_version(session_id, existing.version)
            .await
            .map_err(|error| {
                ApplicationError::internal(format!(
                    "failed to assert session version before rename: {error}"
                ))
            })?;

        self.service()
            .replace_session(
                session_id,
                crate::dto::SessionUpdateRequest {
                    title: Some(title),
                    favorite: None,
                    pinned: None,
                    auto_title: None,
                    prompts: None,
                    profile: None,
                },
            )
            .await
            .map_err(|error| {
                ApplicationError::internal(format!("failed to rename session: {error}"))
            })
    }

    async fn resolve_workspace_resource(
        &self,
        create_if_missing: bool,
    ) -> Result<WorkspaceResource, ApplicationError> {
        self.service()
            .resolve_workspace(WorkspaceResolveRequest {
                workspace: WorkspacePathRequest {
                    path: self.workspace_root().to_string_lossy().to_string(),
                },
                create_if_missing,
            })
            .await
            .map_err(|error| {
                ApplicationError::internal(format!("failed to resolve workspace: {error}"))
            })
    }

    async fn current_workspace_id(&self) -> Result<i64, ApplicationError> {
        Ok(self
            .resolve_workspace_resource(true)
            .await
            .map_err(|error| {
                ApplicationError::internal(format!("failed to resolve current workspace: {error}"))
            })?
            .id)
    }

    async fn list_sessions_query(
        &self,
        query: ListSessionsParams,
    ) -> Result<Vec<SessionResource>, ApplicationError> {
        let mut cursor = query.cursor.clone();
        let limit = query.limit.unwrap_or(200);
        let mut items = Vec::new();

        loop {
            let page = self
                .service()
                .list_sessions(SessionListQuery {
                    pagination: SearchPaginationQuery {
                        pagination: CursorPaginationQuery {
                            cursor: cursor.clone(),
                            limit: Some(limit),
                        },
                        search: query.search.clone(),
                    },
                    workspace_id: query.workspace_id,
                    parent_id: query.parent_id,
                    roots: query.roots,
                    exclude_subagents: query.exclude_subagents,
                    bucket: query.bucket,
                    ..Default::default()
                })
                .await?;
            cursor = page.page.next_cursor.clone();
            items.extend(page.items);
            if !page.page.has_more || cursor.is_none() {
                break;
            }
        }

        Ok(items)
    }

    async fn resolve_session_root(
        &self,
        session_id: i64,
    ) -> Result<SessionResource, ApplicationError> {
        let mut current = self.get_session(session_id).await?.ok_or_else(|| {
            ApplicationError::internal(format!("session not found: {session_id}"))
        })?;
        while let Some(parent_id) = current.parent_id {
            current = self.get_session(parent_id).await?.ok_or_else(|| {
                ApplicationError::internal(format!("session not found: {parent_id}"))
            })?;
        }
        Ok(current)
    }
}

fn session_attention_priority(state: &agena_api::resource::SessionState) -> u8 {
    match state {
        agena_api::resource::SessionState::Running { requests, .. } if !requests.is_empty() => 3,
        agena_api::resource::SessionState::AwaitingInteraction { .. } => 2,
        _ => 0,
    }
}

/// Read-back is a separate observation after the runtime confirmation. Every
/// execution command uses this boundary so a projection failure cannot change
/// its acknowledgement into an ordinary rejected request.
async fn session_command_resource(
    outcome: agena_runtime::SessionExecutionCommandOutcome,
    projection: impl std::future::Future<Output = Result<SessionExecutionResource, ApplicationError>>,
) -> Result<SessionExecutionResource, ApplicationError> {
    let mut resource = projection.await.map_err(|cause| {
        ApplicationError::committed_command_projection_unavailable(outcome, cause)
    })?;
    resource.receipt =
        outcome.receipt.map(
            |receipt| agena_api::resource::SessionExecutionReceiptResource {
                execution_id: receipt.execution_id.0,
                message_id: receipt.message_id.get(),
                attempt_generation: receipt.attempt_generation.get(),
                turn_id: receipt.turn_id.0,
                reply_id: receipt.reply_id.0,
            },
        );
    Ok(resource)
}
