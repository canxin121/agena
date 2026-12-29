//! Session lifecycle, runs, execution attempts, checkpoints, teams, queues, and external agents.

use std::time::Duration;

use agena_api::{
    commands::{ContinueRunParams, ReplyPermissionParams, ReplyUserInputParams, SubmitRunParams},
    resource::{RunOptions, SessionExecutionResource, SessionOverviewResource, SessionResource},
};

use super::{AgenaClient, SessionConnection};
use crate::error::ClientError;

impl AgenaClient {
    /// Fetches the active execution plan state for `session_id`.
    pub async fn session_plan(
        &self,
        session_id: i64,
        force: bool,
    ) -> Result<agena_api::resource::PluginToolInvokeResponse, ClientError> {
        self.conditional_json(
            &format!("session:{session_id}:plan"),
            self.endpoint(&Self::session_path(session_id, "/plan")),
            force,
        )
        .await
    }

    /// Lists persisted checkpoints recorded for `session_id`.
    pub async fn list_session_checkpoints(
        &self,
        session: i64,
    ) -> Result<agena_domain::session_checkpoints::SessionCheckpointListResponse, ClientError> {
        self.get_json(&Self::session_path(session, "/checkpoints"))
            .await
    }

    /// Fetches the active agent-team state for `session_id`.
    pub async fn session_team(
        &self,
        session: i64,
    ) -> Result<agena_domain::agent_teams::AgentTeamSessionResponse, ClientError> {
        self.get_json(&format!("/api/v1/sessions/{session}/team"))
            .await
    }

    /// Shuts down the active agent team in `session_id`.
    pub async fn shutdown_session_team(
        &self,
        session: i64,
        request: agena_domain::agent_teams::AgentTeamShutdownHttpRequest,
    ) -> Result<agena_domain::agent_teams::AgentTeamSessionResponse, ClientError> {
        self.post_json(
            &format!("/api/v1/sessions/{session}/team/shutdown"),
            request,
        )
        .await
    }

    /// Fetches the Git diff of a teammate's isolated worktree.
    pub async fn session_team_worktree_diff(
        &self,
        session: i64,
        target: &str,
    ) -> Result<agena_domain::agent_teams::AgentTeamWorktreeDiff, ClientError> {
        let encoded: String = url::form_urlencoded::byte_serialize(target.as_bytes()).collect();
        self.get_json(&format!(
            "/api/v1/sessions/{session}/team/members/{encoded}/worktree/diff"
        ))
        .await
    }

    /// Integrates changes from a teammate's isolated worktree into the main workspace.
    pub async fn session_team_worktree_integrate(
        &self,
        session: i64,
        target: &str,
        request: agena_domain::agent_teams::AgentTeamWorktreeIntegrateHttpRequest,
    ) -> Result<agena_domain::agent_teams::AgentTeamWorktreeIntegrateResult, ClientError> {
        let encoded: String = url::form_urlencoded::byte_serialize(target.as_bytes()).collect();
        self.post_json(
            &format!("/api/v1/sessions/{session}/team/members/{encoded}/worktree/integrate"),
            request,
        )
        .await
    }

    /// Discards a teammate's isolated worktree without integrating changes.
    pub async fn session_team_worktree_discard(
        &self,
        session: i64,
        target: &str,
        request: agena_domain::agent_teams::AgentTeamWorktreeDiscardHttpRequest,
    ) -> Result<agena_domain::agent_teams::AgentTeamWorktreeDiscardResult, ClientError> {
        let encoded: String = url::form_urlencoded::byte_serialize(target.as_bytes()).collect();
        self.post_json(
            &format!("/api/v1/sessions/{session}/team/members/{encoded}/worktree/discard"),
            request,
        )
        .await
    }

    /// Computes the file diff between the current workspace and a session checkpoint.
    pub async fn session_checkpoint_diff(
        &self,
        session: i64,
        entry_id: i64,
    ) -> Result<agena_domain::session_checkpoints::SessionCheckpointDiffResponse, ClientError> {
        self.get_json(&Self::session_path(session, &format!("/checkpoints/{entry_id}/diff")))
        .await
    }

    /// Rewinds a session to an earlier checkpoint, optionally restoring workspace files.
    pub async fn rewind_session_with_files(
        &self,
        session: i64,
        at_message_id: i64,
        mode: agena_domain::RewindMode,
        restore_files: bool,
    ) -> Result<serde_json::Value, ClientError> {
        self.post_json(
            &Self::session_path(session, "/rewind"),
            serde_json::json!({
                "at_message_id": at_message_id,
                "mode": mode,
                "restore_files": restore_files,
            }),
        )
        .await
    }

    /// Creates a new session in the target workspace with default configuration.
    pub async fn create_session(
        &self,
        workspace_id: i64,
        title: impl Into<String>,
        parent_id: Option<i64>,
    ) -> Result<SessionResource, ClientError> {
        self.create_session_with_auto_title(workspace_id, title, parent_id, false)
            .await
    }

    /// Create a session whose placeholder may be replaced by the title worker.
    pub async fn create_session_with_auto_title(
        &self,
        workspace_id: i64,
        title: impl Into<String>,
        parent_id: Option<i64>,
        auto_title: bool,
    ) -> Result<SessionResource, ClientError> {
        self.create_session_with_profile(workspace_id, title, parent_id, auto_title, None)
            .await
    }

    /// Create a session with a named agent profile. An empty profile uses the
    /// automatic main role; omission inherits the parent or configured default.
    pub async fn create_session_with_profile(
        &self,
        workspace_id: i64,
        title: impl Into<String>,
        parent_id: Option<i64>,
        auto_title: bool,
        profile: Option<String>,
    ) -> Result<SessionResource, ClientError> {
        self.create_session_configured(agena_api::commands::CreateSessionParams {
            workspace_id,
            title: title.into(),
            parent_id,
            auto_title,
            profile,
            prompts: None,
            external_agent: None,
        })
        .await
    }

    /// Creates a new session with explicit provider, model, and runtime configuration.
    pub async fn create_session_configured(
        &self,
        params: agena_api::commands::CreateSessionParams,
    ) -> Result<SessionResource, ClientError> {
        self.post_json("/api/v1/sessions", serde_json::to_value(params)?)
            .await
    }

    /// Select a named agent profile; None clears the saved selection and restores
    /// the automatic role: main for ordinary sessions or worker for subagents.
    pub async fn set_session_profile(
        &self,
        session_id: i64,
        profile: Option<String>,
    ) -> Result<SessionResource, ClientError> {
        self.put_json(
            &Self::session_path(session_id, ""),
            serde_json::json!({ "profile": profile.unwrap_or_default() }),
        )
        .await
    }

    /// Update the durable favorite marker without changing the session title
    /// or pin state.
    pub async fn set_session_favorite(
        &self,
        session_id: i64,
        favorite: bool,
    ) -> Result<SessionResource, ClientError> {
        self.put_json(
            &Self::session_path(session_id, ""),
            serde_json::json!({ "favorite": favorite }),
        )
        .await
    }

    /// Replace the session prompt layer.
    pub async fn set_session_prompts(
        &self,
        session_id: i64,
        prompts: Option<agena_prompt_layers::PromptLayer>,
    ) -> Result<SessionResource, ClientError> {
        self.put_json(
            &Self::session_path(session_id, ""),
            serde_json::json!({ "prompts": prompts }),
        )
        .await
    }

    /// Lists available external agent backends configured on the server.
    pub async fn list_external_agents(
        &self,
    ) -> Result<Vec<agena_domain::ExternalAgentCatalogEntry>, ClientError> {
        self.get_json("/api/v1/acp/agents").await
    }

    /// Fetches runtime options supported by an external agent backend.
    pub async fn external_agent_options(
        &self,
        session_id: i64,
        change: Option<agena_domain::ExternalAgentOptionChange>,
    ) -> Result<agena_domain::ExternalAgentOptions, ClientError> {
        self.request_external_agent_options(
            session_id,
            agena_api::commands::ExternalAgentOptionsParams {
                change,
                preview: false,
                refresh: false,
            },
        )
        .await
    }

    /// Re-queries runtime options directly from the external agent backend,
    /// bypassing cached session options.
    pub async fn refresh_external_agent_options(
        &self,
        session_id: i64,
    ) -> Result<agena_domain::ExternalAgentOptions, ClientError> {
        self.request_external_agent_options(
            session_id,
            agena_api::commands::ExternalAgentOptionsParams {
                change: None,
                preview: false,
                refresh: true,
            },
        )
        .await
    }

    /// Previews resolved options for an external agent before creating a session.
    pub async fn preview_external_agent_options(
        &self,
        session_id: i64,
    ) -> Result<agena_domain::ExternalAgentOptions, ClientError> {
        self.request_external_agent_options(
            session_id,
            agena_api::commands::ExternalAgentOptionsParams {
                change: None,
                preview: true,
                refresh: false,
            },
        )
        .await
    }

    async fn request_external_agent_options(
        &self,
        session_id: i64,
        params: agena_api::commands::ExternalAgentOptionsParams,
    ) -> Result<agena_domain::ExternalAgentOptions, ClientError> {
        self.post_json(
            &Self::session_path(session_id, "/agent-options"),
            serde_json::to_value(params)?,
        )
        .await
    }

    /// Fetches stored authentication status for an external agent backend.
    pub async fn external_agent_auth(
        &self,
        session_id: i64,
        action: agena_domain::ExternalAgentAuthAction,
    ) -> Result<agena_domain::ExternalAgentAuth, ClientError> {
        self.post_json(
            &Self::session_path(session_id, "/agent-auth"),
            serde_json::to_value(action)?,
        )
        .await
    }

    /// Probes live authentication state for an external agent backend.
    pub async fn external_agent_live_auth(
        &self,
        session_id: i64,
    ) -> Result<Option<agena_domain::ExternalAgentAuthStatus>, ClientError> {
        self.get_json(&Self::session_path(session_id, "/agent-auth"))
            .await
    }

    /// Lists providers exposed by an external agent backend.
    pub async fn external_agent_providers(
        &self,
        session_id: i64,
    ) -> Result<agena_domain::ExternalAgentProviders, ClientError> {
        self.get_json(&Self::session_path(session_id, "/agent-providers"))
            .await
    }

    /// Inspects the workspace binding of an external agent session.
    pub async fn external_agent_workspace(
        &self,
        workspace_id: i64,
        action: agena_domain::ExternalAgentWorkspaceAction,
    ) -> Result<agena_domain::ExternalAgentWorkspaceResult, ClientError> {
        self.post_json(
            &format!("/api/v1/workspaces/{workspace_id}/agent-sessions"),
            serde_json::to_value(action)?,
        )
        .await
    }

    /// Delivers mid-run steering input to an active session (falling back to a
    /// normal turn if the session is idle).
    pub async fn steer_input(
        &self,
        session_id: i64,
        document: agena_domain::ComposerDocument,
    ) -> Result<SessionExecutionResource, ClientError> {
        self.post_json(
            &Self::session_path(session_id, "/steer"),
            serde_json::json!({"document": document}),
        )
        .await
    }

    /// Sends a steering instruction to a running external agent session.
    pub async fn steer_external_agent(
        &self,
        session_id: i64,
        text: &str,
    ) -> Result<(), ClientError> {
        self.post_json::<serde_json::Value>(
            &Self::session_path(session_id, "/agent-steer"),
            serde_json::json!({"text": text}),
        )
        .await?;
        Ok(())
    }

    /// Fetches active work status for an external agent session.
    pub async fn external_agent_work(
        &self,
        session_id: i64,
        cancel_id: Option<uuid::Uuid>,
    ) -> Result<Vec<agena_domain::ExternalAgentWorkItem>, ClientError> {
        let path = Self::session_path(session_id, "/agent-work");
        match cancel_id {
            Some(cancel_id) => {
                self.post_json(&path, serde_json::json!({"cancel_id": cancel_id}))
                    .await
            }
            None => self.get_json(&path).await,
        }
    }

    /// Fetches metadata and runtime state for an external agent session.
    pub async fn external_agent_session(
        &self,
        session_id: i64,
        action: agena_domain::ExternalAgentSessionAction,
    ) -> Result<agena_domain::ExternalAgentSessionResult, ClientError> {
        self.post_json(
            &Self::session_path(session_id, "/agent-session"),
            serde_json::to_value(action)?,
        )
        .await
    }

    /// Read the fully resolved prompt for one session without starting a run.
    pub async fn session_prompt_preview(
        &self,
        session_id: i64,
    ) -> Result<agena_prompt_layers::PromptResolution, ClientError> {
        self.get_json(&Self::session_path(session_id, "/prompts/preview"))
            .await
    }

    /// Lists built-in prompt templates available on the server.
    pub async fn builtin_prompts(
        &self,
    ) -> Result<Vec<agena_prompt_layers::BuiltinPrompt>, ClientError> {
        self.get_json("/api/v1/prompts/builtins").await
    }

    /// Fetches the full built-in prompt catalog with metadata.
    pub async fn builtin_prompt_catalog(
        &self,
    ) -> Result<Vec<agena_prompt_layers::BuiltinPrompt>, ClientError> {
        self.get_json("/api/v1/prompts/builtins?include_reusable=true")
            .await
    }

    /// Update the independent durable navigation pin.
    pub async fn set_session_pinned(
        &self,
        session_id: i64,
        pinned: bool,
    ) -> Result<SessionResource, ClientError> {
        self.put_json(
            &Self::session_path(session_id, ""),
            serde_json::json!({ "pinned": pinned }),
        )
        .await
    }

    /// Submits a user message to a session, starting or queueing a run.
    pub async fn submit_message(
        &self,
        params: SubmitRunParams,
    ) -> Result<SessionExecutionResource, ClientError> {
        let mut body = serde_json::to_value(params.options)?;
        if let serde_json::Value::Object(ref mut object) = body {
            object.insert(
                "document".to_string(),
                serde_json::to_value(params.document)?,
            );
        }
        self.post_json(
            &Self::session_path(params.session_id, "/messages"),
            body,
        )
        .await
    }

    /// Continues a paused or interrupted session run.
    pub async fn continue_run(
        &self,
        session_id: i64,
        options: RunOptions,
    ) -> Result<SessionExecutionResource, ClientError> {
        let body = serde_json::to_value(options.clone())?;
        let _ = ContinueRunParams {
            session_id,
            options,
        };
        self.post_json(&Self::session_path(session_id, "/continue"), body)
            .await
    }

    /// Lists recurring or one-off schedules bound to a session.
    pub async fn session_schedules(
        &self,
        session_id: i64,
    ) -> Result<Vec<agena_api::resource::ScheduledJobResource>, ClientError> {
        let endpoint = self.endpoint(&Self::session_path(session_id, "/schedules"));
        self.conditional_json(&format!("session:{session_id}:schedules"), endpoint, false)
            .await
    }

    /// Pauses or resumes a session schedule.
    pub async fn set_session_schedule_paused(
        &self,
        session_id: i64,
        schedule_id: uuid::Uuid,
        paused: bool,
    ) -> Result<agena_api::resource::ScheduledJobResource, ClientError> {
        let endpoint = self.endpoint(&Self::session_path(session_id, &format!("/schedules/{schedule_id}")));
        let body = serde_json::json!({ "paused": paused });
        let response = self
            .send_request(reqwest::Method::PATCH, endpoint, Some(&body), None)
            .await?;
        self.parse_json(response).await
    }

    /// Deletes a session schedule.
    pub async fn delete_session_schedule(
        &self,
        session_id: i64,
        schedule_id: uuid::Uuid,
    ) -> Result<(), ClientError> {
        let endpoint = self.endpoint(&Self::session_path(session_id, &format!("/schedules/{schedule_id}")));
        self.delete_no_content(endpoint).await
    }

    /// Durable edits owned by this session, independent of current Git status.
    pub async fn session_file_changes(
        &self,
        session_id: i64,
        offset: usize,
        summary: bool,
        path: Option<&str>,
        max_bytes: usize,
    ) -> Result<agena_api::resource::SessionFileChangesResource, ClientError> {
        let mut url = self.endpoint(&Self::session_path(session_id, "/file-changes"));
        url.query_pairs_mut()
            .append_pair("offset", &offset.to_string())
            .append_pair("limit", "40")
            .append_pair("summary", if summary { "true" } else { "false" })
            .append_pair("max_bytes", &max_bytes.to_string());
        if let Some(path) = path {
            url.query_pairs_mut().append_pair("path", path);
        }
        self.conditional_json(&format!("session:{session_id}:files"), url, false)
            .await
    }

    /// Set the session's selected permission policy through
    /// `PUT /api/v1/sessions/{session_id}/permission`.
    pub async fn set_session_permission(
        &self,
        session_id: i64,
        permission: agena_api::resource::PermissionConfigResource,
    ) -> Result<SessionExecutionResource, ClientError> {
        self.put_json(
            &Self::session_path(session_id, "/permission"),
            serde_json::json!({ "permission": permission }),
        )
        .await
    }

    /// Lists tools available inside `session_id`.
    pub async fn session_tools(&self, session_id: i64) -> Result<serde_json::Value, ClientError> {
        self.get_json(&format!("/api/v1/sessions/{session_id}/tools"))
            .await
    }

    /// Explicitly invokes a tool inside a session context.
    pub async fn invoke_session_tool(
        &self,
        session_id: i64,
        tool: &str,
        input: Option<serde_json::Value>,
    ) -> Result<serde_json::Value, ClientError> {
        self.post_json(
            &format!("/api/v1/sessions/{session_id}/tools/invoke"),
            serde_json::json!({
                "tool": tool,
                "input": input,
            }),
        )
        .await
    }

    /// Triggers context compaction for a session.
    pub async fn compact_session(
        &self,
        session_id: i64,
        options: RunOptions,
    ) -> Result<SessionExecutionResource, ClientError> {
        self.post_json(
            &format!("/api/v1/sessions/{session_id}/compact"),
            serde_json::to_value(options)?,
        )
        .await
    }

    /// Start a conversation over without deleting its stored history.
    pub async fn clear_session(
        &self,
        session_id: i64,
        context_only: bool,
    ) -> Result<SessionResource, ClientError> {
        self.post_json(
            &Self::session_path(session_id, "/clear"),
            serde_json::json!({
                "mode": if context_only { "context_only" } else { "history" },
            }),
        )
        .await
    }

    /// Updates the active provider, model, or reasoning/speed selection for a session.
    pub async fn update_session_selection(
        &self,
        session_id: i64,
        options: RunOptions,
    ) -> Result<SessionExecutionResource, ClientError> {
        self.put_json(
            &format!("/api/v1/sessions/{session_id}/selection"),
            serde_json::to_value(options)?,
        )
        .await
    }

    /// Query one accepted attempt, retaining its identity across retry and
    /// explicitly distinguishing terminal, settled, recovered and superseded.
    pub async fn execution_attempt(
        &self,
        session_id: i64,
        execution_id: uuid::Uuid,
        attempt_generation: i64,
    ) -> Result<agena_api::resource::ExecutionAttemptResource, ClientError> {
        self.get_json(&Self::session_path(session_id, &format!("/executions/{execution_id}/attempts/{attempt_generation}")))
        .await
    }

    /// Atomically cancel one generation. ExecutionMismatch means a later
    /// attempt owns the execution and was left untouched. This does not pause
    /// the session's queue; use cancel_run for user-facing session stop.
    pub async fn cancel_execution_attempt(
        &self,
        session_id: i64,
        execution_id: uuid::Uuid,
        attempt_generation: i64,
    ) -> Result<agena_domain::CancellationOutcome, ClientError> {
        let url = self.endpoint(&Self::session_path(session_id, &format!("/executions/{execution_id}/attempts/{attempt_generation}")));
        let response = self
            .send_request(reqwest::Method::DELETE, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Wait for a durable terminal decision. Inspect settlement separately;
    /// a recovered or superseded attempt can already have a terminal phase.
    pub async fn wait_execution_attempt_terminal(
        &self,
        session_id: i64,
        execution_id: uuid::Uuid,
        attempt_generation: i64,
        timeout: Duration,
    ) -> Result<agena_api::resource::ExecutionAttemptResource, ClientError> {
        self.wait_execution_attempt(session_id, execution_id, attempt_generation, false, timeout)
            .await
    }

    /// Wait for this kernel to retire the exact attempt's owned effects.
    /// Recovery and retry supersession return an error rather than silently
    /// waiting for a replacement or treating interruption as successful drain.
    /// Dropping this wait does not cancel the server-owned execution.
    pub async fn wait_execution_attempt_settled(
        &self,
        session_id: i64,
        execution_id: uuid::Uuid,
        attempt_generation: i64,
        timeout: Duration,
    ) -> Result<agena_api::resource::ExecutionAttemptResource, ClientError> {
        self.wait_execution_attempt(session_id, execution_id, attempt_generation, true, timeout)
            .await
    }

    async fn wait_execution_attempt(
        &self,
        session_id: i64,
        execution_id: uuid::Uuid,
        attempt_generation: i64,
        settled: bool,
        timeout: Duration,
    ) -> Result<agena_api::resource::ExecutionAttemptResource, ClientError> {
        use agena_api::resource::ExecutionAttemptSettlement;
        tokio::time::timeout(timeout, async {
            loop {
                let attempt = self.execution_attempt(session_id, execution_id, attempt_generation).await?;
                if !settled && attempt.phase.is_terminal()
                    || settled && attempt.settlement == ExecutionAttemptSettlement::Settled
                {
                    return Ok(attempt);
                }
                if matches!(attempt.settlement,
                    ExecutionAttemptSettlement::Recovered | ExecutionAttemptSettlement::Superseded
                ) {
                    return Err(ClientError::Protocol(format!(
                        "attempt {execution_id}/{attempt_generation} cannot reach requested settlement: {:?}",
                        attempt.settlement,
                    )));
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        }).await.map_err(|_| ClientError::Protocol(format!(
            "timed out waiting for attempt {execution_id}/{attempt_generation} to become {}",
            if settled { "settled" } else { "terminal" },
        )))?
    }

    /// Fetches the full state snapshot for a session.
    pub async fn get_session_state(
        &self,
        session_id: i64,
    ) -> Result<SessionExecutionResource, ClientError> {
        self.get_session_state_validated(session_id, false).await
    }

    /// Validate a snapshot after a known notification gap or page mismatch.
    /// A forced read still uses ETag and shares reads queued before dispatch.
    pub async fn get_session_state_validated(
        &self,
        session_id: i64,
        force: bool,
    ) -> Result<SessionExecutionResource, ClientError> {
        self.conditional_json(
            &format!("session:{session_id}:state"),
            self.endpoint(&Self::session_path(session_id, "/state")),
            force,
        )
        .await
    }

    /// Fetches aggregated token and cost metrics for a session.
    pub async fn session_cost_summary(
        &self,
        session_id: i64,
    ) -> Result<agena_domain::SessionCostSummary, ClientError> {
        self.get_json(&Self::session_path(session_id, "/cost"))
            .await
    }

    #[allow(clippy::too_many_arguments)]
    /// Fetches aggregated usage statistics across sessions.
    pub async fn usage_stats(
        &self,
        period: agena_domain::UsagePeriod,
        from: Option<chrono::DateTime<chrono::Utc>>,
        to: Option<chrono::DateTime<chrono::Utc>>,
        provider_ids: &[String],
        model_ids: &[String],
        session_ids: &[i64],
        include_subagents: bool,
        timezone_offset_minutes: i32,
    ) -> Result<agena_domain::UsageStats, ClientError> {
        let mut url = self.endpoint("/api/v1/usage");
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("period", period.label());
            if let Some(from) = from {
                query.append_pair("from", from.to_rfc3339().as_str());
            }
            if let Some(to) = to {
                query.append_pair("to", to.to_rfc3339().as_str());
            }
            if !provider_ids.is_empty() {
                query.append_pair("provider", provider_ids.join(",").as_str());
            }
            if !model_ids.is_empty() {
                query.append_pair("model", model_ids.join(",").as_str());
            }
            if !session_ids.is_empty() {
                query.append_pair(
                    "session",
                    session_ids
                        .iter()
                        .map(i64::to_string)
                        .collect::<Vec<_>>()
                        .join(",")
                        .as_str(),
                );
            }
            query.append_pair("include_subagents", &include_subagents.to_string());
            query.append_pair(
                "timezone_offset_minutes",
                &timezone_offset_minutes.to_string(),
            );
        }
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Fetches the high-level session overview (metadata, runs, pending interactions).
    pub async fn session_overview(
        &self,
        workspace_id: Option<i64>,
        recent_limit: u64,
    ) -> Result<SessionOverviewResource, ClientError> {
        let mut url = self.endpoint("/api/v1/sessions/overview");
        {
            let mut query = url.query_pairs_mut();
            if let Some(workspace_id) = workspace_id {
                query.append_pair("workspace_id", &workspace_id.to_string());
            }
            query.append_pair("recent_limit", &recent_limit.to_string());
        }
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Fetch one tool-call detail section. Transcript snapshots intentionally
    /// omit the collapsed raw sections, so callers should request this only
    /// when the corresponding disclosure row is opened.
    pub async fn session_tool_detail(
        &self,
        session_id: i64,
        part_id: i64,
        section: agena_api::live::ToolDetailSection,
    ) -> Result<agena_api::live::ToolDetailResource, ClientError> {
        let resource = if section == agena_api::live::ToolDetailSection::Presentation {
            format!("part:{part_id}")
        } else {
            format!("part:{part_id}:{}", section.as_str())
        };
        self.conditional_json(
            &resource,
            self.endpoint(&Self::session_path(
                session_id,
                &format!("/parts/{part_id}/tool-sections/{}", section.as_str()),
            )),
            false,
        )
        .await
    }

    /// Fetch one bounded newest-first cursor page. The response rows are
    /// chronological, ready for transcript renderers. Tool-call input,
    /// metadata, and raw output remain omitted until `session_tool_detail`
    /// loads the corresponding disclosure section.
    pub async fn session_parts_page(
        &self,
        session_id: i64,
        limit: u64,
        cursor: Option<&str>,
    ) -> Result<agena_api::live::SessionPartsResource, ClientError> {
        let mut url = self.endpoint(&Self::session_path(session_id, "/parts"));
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("limit", &limit.to_string());
            if let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) {
                query.append_pair("cursor", cursor);
            }
        }
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Reconcile a bounded set of already-loaded memberships. A requested id
    /// absent from the response has been removed or is no longer user-visible.
    pub async fn session_parts_by_ids(
        &self,
        session_id: i64,
        ids: &[i64],
    ) -> Result<agena_api::live::SessionPartsResource, ClientError> {
        let mut url = self.endpoint(&Self::session_path(session_id, "/parts"));
        url.query_pairs_mut().append_pair(
            "ids",
            &ids.iter().map(i64::to_string).collect::<Vec<_>>().join(","),
        );
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Fetch the complete visible part history through the current bounded
    /// cursor-paged parts API. Pages are returned newest-first by cursor but
    /// each page is chronological, so page order is reversed before flattening.
    pub async fn session_all_parts(
        &self,
        session_id: i64,
    ) -> Result<Vec<agena_api::part::PartResource>, ClientError> {
        let mut cursor: Option<String> = None;
        let mut pages = Vec::new();
        loop {
            let page = self
                .session_parts_page(session_id, 200, cursor.as_deref())
                .await?;
            let next_cursor = page.page.next_cursor.clone();
            pages.push(page.parts);
            if !page.page.has_more {
                break;
            }
            let next_cursor = next_cursor.ok_or_else(|| {
                ClientError::Protocol(
                    "parts page reported has_more without a next cursor".to_owned(),
                )
            })?;
            if cursor.as_deref() == Some(next_cursor.as_str()) {
                return Err(ClientError::Protocol(
                    "parts pagination cursor did not advance".to_owned(),
                ));
            }
            cursor = Some(next_cursor);
        }
        pages.reverse();
        Ok(pages.into_iter().flatten().collect())
    }

    /// Read bounded run membership windows and factual summaries.
    pub async fn session_run_window(
        &self,
        session_id: i64,
        limit: u64,
        part_limit: u64,
        cursor: Option<&str>,
    ) -> Result<agena_api::live::SessionPartsResource, ClientError> {
        self.session_run_window_until(session_id, limit, part_limit, cursor, None, None)
            .await
    }

    /// Read bounded run membership windows, optionally paging older runs until
    /// `until_part_id` or `until_user_message_ordinal` is included (capped at
    /// 64 runs per request).
    pub async fn session_run_window_until(
        &self,
        session_id: i64,
        limit: u64,
        part_limit: u64,
        cursor: Option<&str>,
        until_part_id: Option<i64>,
        until_user_message_ordinal: Option<u64>,
    ) -> Result<agena_api::live::SessionPartsResource, ClientError> {
        let mut url = self.endpoint(&Self::session_path(session_id, "/runs"));
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("limit", &limit.to_string());
            query.append_pair("part_limit", &part_limit.to_string());
            if let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) {
                query.append_pair("cursor", cursor);
            }
            if let Some(part_id) = until_part_id {
                query.append_pair("until_part_id", &part_id.to_string());
            }
            if let Some(ordinal) = until_user_message_ordinal {
                query.append_pair("until_user_message_ordinal", &ordinal.to_string());
            }
        }
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Read the lightweight ordered navigation index of all visible message
    /// boundaries in `session_id`.
    pub async fn session_message_index(
        &self,
        session_id: i64,
    ) -> Result<agena_api::live::SessionMessageIndexResource, ClientError> {
        self.get_json(&Self::session_path(session_id, "/message-index"))
            .await
    }

    /// Read a bounded child range in one or more runs. Visual grouping is
    /// entirely the caller's responsibility.
    pub async fn session_run_parts_window(
        &self,
        session_id: i64,
        run_ids: &[i64],
        limit: u64,
        cursor: Option<&str>,
    ) -> Result<agena_api::live::SessionPartsResource, ClientError> {
        let mut url = self.endpoint(&Self::session_path(session_id, "/parts"));
        {
            let mut query = url.query_pairs_mut();
            query.append_pair("limit", &limit.to_string());
            query.append_pair(
                "run_ids",
                &run_ids
                    .iter()
                    .map(i64::to_string)
                    .collect::<Vec<_>>()
                    .join(","),
            );
            if let Some(cursor) = cursor.filter(|cursor| !cursor.is_empty()) {
                query.append_pair("cursor", cursor);
            }
        }
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Connects to `session_id`, returning its initial snapshot and a live update subscription.
    pub async fn connect_session(&self, session_id: i64) -> Result<SessionConnection, ClientError> {
        let subscription = self
            .stream_changes(agena_api::Scope::Session { session_id })
            .await?;
        match self.get_session_state(session_id).await {
            Ok(snapshot) => Ok(SessionConnection {
                snapshot,
                subscription,
            }),
            Err(error) => {
                drop(subscription);
                Err(error)
            }
        }
    }

    /// Removes and returns the next queued user message for immediate handling.
    pub async fn take_queued_message(
        &self,
        session_id: i64,
        execution_id: agena_domain::ExecutionId,
    ) -> Result<agena_domain::ComposerDocument, ClientError> {
        self.post_json(
            &Self::session_path(session_id, &format!("/queue/{execution_id}/take")),
            serde_json::json!({"request_id": agena_domain::CommandId::new()}),
        )
        .await
    }

    /// Removes a queued user message and immediately steers the active run with it.
    pub async fn steer_queued_message(
        &self,
        session_id: i64,
        execution_id: agena_domain::ExecutionId,
    ) -> Result<SessionExecutionResource, ClientError> {
        self.post_json(
            &Self::session_path(session_id, &format!("/queue/{execution_id}/steer")),
            serde_json::json!({"request_id": agena_domain::CommandId::new()}),
        )
        .await
    }

    /// Fetches a queued message payload for editing.
    pub async fn queued_message_for_edit(
        &self,
        session_id: i64,
        execution: agena_domain::ExecutionId,
    ) -> Result<agena_api::resource::QueuedMessageEditResource, ClientError> {
        self.get_json(&Self::session_path(session_id, &format!("/queue/{execution}")))
            .await
    }

    /// Updates the text or attachments of a queued user message.
    pub async fn edit_queued_message(
        &self,
        session_id: i64,
        execution: agena_domain::ExecutionId,
        expected_revision: i64,
        document: agena_domain::ComposerDocument,
    ) -> Result<SessionExecutionResource, ClientError> {
        self.put_json(&Self::session_path(session_id, &format!("/queue/{execution}")),
            serde_json::json!({"request_id": agena_domain::CommandId::new(), "expected_revision":expected_revision,"document":document}),
        ).await
    }

    /// Deletes a queued user message by id.
    pub async fn delete_queued_message(
        &self,
        session_id: i64,
        execution: agena_domain::ExecutionId,
    ) -> Result<SessionExecutionResource, ClientError> {
        let body = serde_json::json!({"request_id": agena_domain::CommandId::new()});
        let response = self
            .send_request(
                reqwest::Method::DELETE,
                self.endpoint(&Self::session_path(session_id, &format!("/queue/{execution}"))),
                Some(&body),
                None,
            )
            .await?;
        self.parse_json(response).await
    }

    /// Pauses or resumes automatic draining of a session's message queue.
    pub async fn set_message_queue_paused(
        &self,
        session_id: i64,
        paused: bool,
    ) -> Result<SessionExecutionResource, ClientError> {
        self.post_json(
            &Self::session_path(session_id, "/queue/pause"),
            serde_json::json!({"paused": paused}),
        )
        .await
    }

    /// Clears all pending messages from a session's message queue.
    pub async fn clear_message_queue(
        &self,
        session_id: i64,
    ) -> Result<SessionExecutionResource, ClientError> {
        self.post_json(
            &Self::session_path(session_id, "/queue/clear"),
            serde_json::json!({"request_id": agena_domain::CommandId::new()}),
        )
        .await
    }

    /// Cancels an active run in a session.
    pub async fn cancel_run(
        &self,
        session_id: i64,
        execution_id: Option<agena_domain::ExecutionId>,
    ) -> Result<agena_domain::CancellationOutcome, ClientError> {
        self.post_json(
            &Self::session_path(session_id, "/cancel"),
            serde_json::json!({ "execution_id": execution_id }),
        )
        .await
    }

    /// Submits a user decision for a pending permission request.
    pub async fn reply_permission(
        &self,
        params: ReplyPermissionParams,
    ) -> Result<SessionExecutionResource, ClientError> {
        let mut body = serde_json::to_value(params.options)?;
        if let serde_json::Value::Object(ref mut object) = body {
            object.insert("reply".to_string(), serde_json::to_value(params.reply)?);
        }
        self.post_json(
            &Self::session_path(params.session_id, "/permission-replies"),
            body,
        )
        .await
    }

    /// Submits a user response for a pending interactive input request.
    pub async fn reply_user_input(
        &self,
        params: ReplyUserInputParams,
    ) -> Result<SessionExecutionResource, ClientError> {
        let mut body = serde_json::to_value(params.options)?;
        if let serde_json::Value::Object(ref mut object) = body {
            object.insert("reply".to_string(), serde_json::to_value(params.reply)?);
        }
        self.post_json(
            &Self::session_path(params.session_id, "/user-input-replies"),
            body,
        )
        .await
    }

    /// Marks a pending interactive request as presented to the user.
    pub async fn mark_interactive_request_presented(
        &self,
        session_id: i64,
        request_id: &str,
    ) -> Result<SessionExecutionResource, ClientError> {
        let mut url = self.endpoint(&Self::session_path(session_id, "/interactive"));
        url.path_segments_mut()
            .map_err(|()| ClientError::Protocol("server URL cannot carry path segments".into()))?
            .push(request_id)
            .push("present");
        let body = serde_json::json!({});
        let response = self
            .send_request(reqwest::Method::POST, url, Some(&body), None)
            .await?;
        self.parse_json(response).await
    }
}
