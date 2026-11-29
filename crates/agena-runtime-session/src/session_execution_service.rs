//! Runtime-facing session execution commands with stable request and outcome
//! values. Message-part submission remains a separate concrete adapter while
//! it carries core-owned content values.

use async_trait::async_trait;

use crate::{
    SessionExecutionReplyRequest, SessionExecutionRequest, SessionForkRequest,
    SessionPermissionReplyRequest, SessionRewindRequest, SessionRunOptions, SessionUserRunRequest,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Outcome of a session execution command.
pub struct SessionExecutionCommandOutcome {
    pub session_id: i64,
    pub receipt: Option<SessionExecutionReceipt>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Receipt of an accepted session execution.
pub struct SessionExecutionReceipt {
    pub execution_id: agena_domain::ExecutionId,
    pub message_id: agena_domain::session_kernel::EntryId,
    pub attempt_generation: agena_domain::session_kernel::AttemptGeneration,
    pub turn_id: agena_domain::TurnId,
    pub reply_id: agena_domain::AssistantReplyId,
}

impl SessionExecutionCommandOutcome {
    pub fn completed(session_id: i64) -> Self {
        Self {
            session_id,
            receipt: None,
        }
    }

    pub fn accepted(
        session_id: i64,
        execution_id: agena_domain::ExecutionId,
        message_id: agena_domain::session_kernel::EntryId,
        attempt_generation: agena_domain::session_kernel::AttemptGeneration,
        turn_id: agena_domain::TurnId,
        reply_id: agena_domain::AssistantReplyId,
    ) -> Self {
        Self {
            session_id,
            receipt: Some(SessionExecutionReceipt {
                execution_id,
                message_id,
                attempt_generation,
                turn_id,
                reply_id,
            }),
        }
    }
}

#[derive(Debug, Clone)]
pub enum SessionModelSwitchOutcome {
    Applied {
        system_messages: Vec<String>,
    },
    ConfirmationRequired {
        request: agena_domain::ModelSwitchConfirmation,
        system_messages: Vec<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Error of a session execution command.
pub struct SessionExecutionCommandError {
    pub failure: agena_failure::Failure,
}

impl SessionExecutionCommandError {
    pub fn from_failure(failure: agena_failure::Failure) -> Self {
        Self { failure }
    }
}

impl std::fmt::Display for SessionExecutionCommandError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.failure.user.fallback.as_str())
    }
}

impl std::error::Error for SessionExecutionCommandError {}

#[async_trait]
/// Service that accepts session execution commands.
pub trait SessionExecutionCommandService: Send + Sync {
    /// Resolve a new or explicitly changed profile and validate the same
    /// effective policy used by execution before any session state is written.
    async fn prepare_session_profile(
        &self,
        workspace_id: Option<i64>,
        configuration: agena_storage::kernel::SessionConfiguration,
        requested: Option<String>,
        use_default: bool,
    ) -> Result<agena_storage::kernel::SessionConfiguration, SessionExecutionCommandError>;

    async fn session_started(
        &self,
        _session: i64,
        _source: agena_plugin_host::SessionStartSource,
    ) -> Result<(), SessionExecutionCommandError> {
        Ok(())
    }

    async fn session_setup(
        &self,
        _input: agena_plugin_host::sdk::ImportedSessionSetupInput,
    ) -> Result<(), SessionExecutionCommandError> {
        Ok(())
    }

    async fn provision_session_worktree(
        &self,
        _session: i64,
        _request: agena_domain::SessionWorktreeRequest,
    ) -> Result<(), SessionExecutionCommandError> {
        Ok(())
    }

    async fn clear_runtime_session(
        &self,
        _session: i64,
        _mode: crate::SessionClearMode,
    ) -> Result<bool, SessionExecutionCommandError> {
        Ok(false)
    }

    async fn session_ended(&self, _session: i64, _reason: agena_plugin_host::SessionEndReason) {}

    async fn list_claude_channels(
        &self,
        session: i64,
    ) -> Result<Vec<agena_domain::claude_channels::ClaudeChannelView>, SessionExecutionCommandError>;

    async fn list_declared_claude_channels(
        &self,
        session: i64,
    ) -> Result<Vec<agena_domain::claude_channels::ClaudeChannelDefinition>, SessionExecutionCommandError>;

    async fn configure_claude_channel(
        &self,
        session: i64,
        action: agena_domain::claude_channels::ClaudeChannelAction,
    ) -> Result<Vec<agena_domain::claude_channels::ClaudeChannelView>, SessionExecutionCommandError>;

    async fn register_working_directory(
        &self,
        session: i64,
        request: agena_domain::RegisterSessionWorkingDirectory,
    ) -> Result<agena_domain::SessionWorkingDirectoryRegistration, SessionExecutionCommandError>;

    async fn remove_working_directory(
        &self,
        session: i64,
        request: agena_domain::RemoveSessionWorkingDirectory,
    ) -> Result<agena_domain::SessionWorkingDirectoryRemoval, SessionExecutionCommandError>;

    async fn session_team(
        &self,
        _session: i64,
    ) -> Result<Option<agena_domain::agent_teams::AgentTeamSnapshot>, SessionExecutionCommandError>
    {
        Ok(None)
    }

    async fn shutdown_session_team(
        &self,
        _session: i64,
        _request: agena_domain::agent_teams::AgentTeamShutdownHttpRequest,
    ) -> Result<Option<agena_domain::agent_teams::AgentTeamSnapshot>, SessionExecutionCommandError>
    {
        Ok(None)
    }

    async fn session_team_worktree_diff(
        &self,
        _session: i64,
        _target: String,
    ) -> Result<agena_domain::agent_teams::AgentTeamWorktreeDiff, SessionExecutionCommandError> {
        Err(SessionExecutionCommandError::from_failure(
            crate::service_failure::unexpected_service_failure(
                "session.team.worktree.unavailable",
                "team worktree diff requires session runtime",
                "team worktree diff requires session runtime",
            ),
        ))
    }

    async fn session_team_worktree_integrate(
        &self,
        _session: i64,
        _target: String,
        _request: agena_domain::agent_teams::AgentTeamWorktreeIntegrateHttpRequest,
    ) -> Result<
        agena_domain::agent_teams::AgentTeamWorktreeIntegrateResult,
        SessionExecutionCommandError,
    > {
        Err(SessionExecutionCommandError::from_failure(
            crate::service_failure::unexpected_service_failure(
                "session.team.worktree.unavailable",
                "team worktree integrate requires session runtime",
                "team worktree integrate requires session runtime",
            ),
        ))
    }

    async fn session_team_worktree_discard(
        &self,
        _session: i64,
        _target: String,
        _request: agena_domain::agent_teams::AgentTeamWorktreeDiscardHttpRequest,
    ) -> Result<
        agena_domain::agent_teams::AgentTeamWorktreeDiscardResult,
        SessionExecutionCommandError,
    > {
        Err(SessionExecutionCommandError::from_failure(
            crate::service_failure::unexpected_service_failure(
                "session.team.worktree.unavailable",
                "team worktree discard requires session runtime",
                "team worktree discard requires session runtime",
            ),
        ))
    }

    async fn list_session_checkpoints(
        &self,
        _session: i64,
    ) -> Result<
        agena_domain::session_checkpoints::SessionCheckpointListResponse,
        SessionExecutionCommandError,
    > {
        Ok(Default::default())
    }

    async fn session_checkpoint_diff(
        &self,
        _session: i64,
        _entry_id: i64,
    ) -> Result<
        agena_domain::session_checkpoints::SessionCheckpointDiffResponse,
        SessionExecutionCommandError,
    > {
        Err(SessionExecutionCommandError::from_failure(
            crate::service_failure::unexpected_service_failure(
                "session.checkpoints.unavailable",
                "session checkpoints require session runtime",
                "session checkpoints require session runtime",
            ),
        ))
    }

    /// Delete through the runtime when it owns the session lifecycle.
    async fn delete_runtime_session(&self, _session: i64) -> Result<bool, SessionExecutionCommandError> {
        Ok(false)
    }

    async fn list_external_agents(
        &self,
    ) -> Result<Vec<agena_domain::ExternalAgentCatalogEntry>, SessionExecutionCommandError>;

    async fn external_agent_options(
        &self,
        session_id: i64,
        change: Option<agena_domain::ExternalAgentOptionChange>,
        preview: bool,
    ) -> Result<agena_domain::ExternalAgentOptions, SessionExecutionCommandError>;

    async fn external_agent_workspace(
        &self,
        workspace_id: i64,
        action: agena_domain::ExternalAgentWorkspaceAction,
    ) -> Result<agena_domain::ExternalAgentWorkspaceResult, SessionExecutionCommandError>;

    async fn external_agent_session(
        &self,
        session_id: i64,
        action: agena_domain::ExternalAgentSessionAction,
    ) -> Result<agena_domain::ExternalAgentSessionResult, SessionExecutionCommandError>;

    async fn external_agent_auth(
        &self,
        session_id: i64,
        action: agena_domain::ExternalAgentAuthAction,
    ) -> Result<agena_domain::ExternalAgentAuth, SessionExecutionCommandError>;

    async fn external_agent_auth_by_agent(
        &self,
        agent: agena_domain::ExternalAgent,
        action: agena_domain::ExternalAgentAuthAction,
    ) -> Result<agena_domain::ExternalAgentAuth, SessionExecutionCommandError>;

    async fn external_agent_live_auth(
        &self,
        session_id: i64,
    ) -> Result<Option<agena_domain::ExternalAgentAuthStatus>, SessionExecutionCommandError>;

    async fn external_agent_providers(
        &self,
        session_id: i64,
    ) -> Result<agena_domain::ExternalAgentProviders, SessionExecutionCommandError>;

    async fn external_agent_providers_by_agent(
        &self,
        agent: agena_domain::ExternalAgent,
    ) -> Result<agena_domain::ExternalAgentProviders, SessionExecutionCommandError>;

    async fn external_agent_work(
        &self,
        session_id: i64,
        cancel_id: Option<uuid::Uuid>,
    ) -> Result<Vec<agena_domain::ExternalAgentWorkItem>, SessionExecutionCommandError>;

    async fn ensure_bot_session(&self) -> Result<i64, SessionExecutionCommandError>;
    async fn list_bots(
        &self,
        include_archived: bool,
    ) -> Result<agena_assistant::bot::BotList, SessionExecutionCommandError>;
    async fn create_bot(
        &self,
        create: agena_assistant::bot::BotCreate,
    ) -> Result<agena_assistant::bot::BotProfile, SessionExecutionCommandError>;
    async fn get_bot(
        &self,
        id: uuid::Uuid,
    ) -> Result<agena_assistant::bot::BotProfile, SessionExecutionCommandError>;
    async fn update_bot(
        &self,
        id: uuid::Uuid,
        update: agena_assistant::bot::BotUpdate,
    ) -> Result<agena_assistant::bot::BotProfile, SessionExecutionCommandError>;
    async fn archive_bot(
        &self,
        id: uuid::Uuid,
        archive: agena_assistant::bot::BotArchive,
    ) -> Result<agena_assistant::bot::BotProfile, SessionExecutionCommandError>;
    async fn ensure_named_bot_session(
        &self,
        id: uuid::Uuid,
    ) -> Result<agena_assistant::bot::BotSession, SessionExecutionCommandError>;
    /// Start a new conversation for this Bot instead of reusing the latest one.
    async fn create_bot_conversation(
        &self,
        id: uuid::Uuid,
        title: Option<String>,
    ) -> Result<agena_assistant::bot::BotSession, SessionExecutionCommandError>;
    async fn ensure_default_bot_profile(
        &self,
    ) -> Result<agena_assistant::bot::BotProfile, SessionExecutionCommandError>;

    async fn edit_queued_message(
        &self,
        request: crate::SessionQueuedMessageEditRequest,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError>;

    async fn create_session(
        &self,
        request: crate::SessionCreateRequest,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError>;

    /// Return after the user run's parts have been committed and published.
    /// Provider execution continues in the background; clients can immediately
    /// read and render the stored message without creating local message parts.
    async fn submit_user_run(
        &self,
        request: SessionUserRunRequest,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError>;

    async fn steer_input(
        &self,
        session_id: i64,
        document: agena_domain::ComposerDocument,
    ) -> Result<(), SessionExecutionCommandError>;

    async fn continue_session(
        &self,
        request: SessionExecutionRequest,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError>;

    async fn compact_session(
        &self,
        request: SessionExecutionRequest,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError>;

    async fn rewind_session(
        &self,
        request: SessionRewindRequest,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError>;

    async fn fork_session(
        &self,
        request: SessionForkRequest,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError>;

    /// Import a complete archive from a caller-owned file without materializing
    /// it in memory. The file must remain available until this call completes
    /// or is cancelled. Reusing the request ID with the same archive returns
    /// the original session. Imported work is never scheduled.
    async fn import_session_file(
        &self,
        request_id: agena_domain::CommandId,
        path: &std::path::Path,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError>;

    async fn reply_permission(
        &self,
        request: SessionPermissionReplyRequest,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError>;

    async fn reply_user_input(
        &self,
        request: SessionExecutionReplyRequest<agena_domain::UserInputReply>,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError>;

    /// Durable, idempotent acknowledgement that an interactive user-input
    /// request has been shown to the user. Clients call this when they open
    /// the request (fire-and-forget); the session manager persists the
    /// presentation so a never-presented request still auto-popups after a
    /// restart or on another client, while a presented-but-unanswered request
    /// can be surfaced through a persistent attention hint.
    async fn mark_interactive_request_presented(
        &self,
        session_id: i64,
        request_id: String,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError>;

    /// Clear explicit model/mode overrides and resume profile inheritance.
    async fn clear_session_selection(
        &self,
        session_id: i64,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError>;

    async fn update_session_selection(
        &self,
        session_id: i64,
        options: SessionRunOptions,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError>;

    async fn change_session_selection(
        &self,
        session_id: i64,
        options: Option<SessionRunOptions>,
        interaction: agena_domain::ModelSwitchInteraction,
    ) -> Result<SessionModelSwitchOutcome, SessionExecutionCommandError>;

    /// Replace the persisted per-session permission selection using the
    /// domain-owned policy value.
    async fn set_session_permission(
        &self,
        session_id: i64,
        permission: agena_domain::PermissionConfig,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError>;

    async fn set_session_permission_profile(
        &self,
        session_id: i64,
        profile: Option<String>,
    ) -> Result<SessionExecutionCommandOutcome, SessionExecutionCommandError>;

    /// Persist durable ACP session settings (permissions, prompts, directories,
    /// and agent profile) into the instance database when in ACP scope.
    async fn sync_acp_session_state(
        &self,
        _session_id: i64,
    ) -> Result<(), SessionExecutionCommandError> {
        Ok(())
    }
}
