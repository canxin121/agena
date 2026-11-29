//! Bounded, read-only session projections. Transcript content is read through
//! kernel history/content capabilities and is never retained on this value.
use agena_domain::{
    AgentStatus, ExecutionSelection, PermissionConfig, SessionConversation, SessionLifecycleState,
    SessionRelationKind, WorkflowState,
};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Session {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub root_id: i64,
    pub depth: i64,
    pub workspace_id: Option<i64>,
    pub title: String,
    pub favorite: bool,
    pub pinned: bool,
    pub version: i64,
    pub relation_kind: SessionRelationKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub external_agent: Option<agena_domain::ExternalAgent>,
    pub lifecycle_state: SessionLifecycleState,
    pub agent_name: Option<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    pub message_count: u64,
    pub workflow: WorkflowState,
    pub execution: SessionExecutionContext,
    pub agent_status: Option<AgentStatus>,
    pub agent_started_at_ms: Option<i64>,
    pub agent_finished_at_ms: Option<i64>,
    pub agent_failure: Option<agena_failure::Failure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_list_id: Option<String>,
}

impl Session {
    pub fn blocked(&self) -> bool {
        self.workflow == WorkflowState::AwaitingInteraction
    }
    pub fn workflow_state(&self) -> WorkflowState {
        self.workflow
    }
    pub fn is_subagent(&self) -> bool {
        self.relation_kind.is_subagent()
    }
    pub fn effective_workspace_root(&self) -> Option<&Path> {
        self.execution.effective_workspace_root.as_deref()
    }
}

/// A request-scoped execution context; it carries policy and routing only.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct SessionExecutionContext {
    #[serde(default)]
    pub global: bool,
    /// Conversation identity is independent of its execution workspace.
    #[serde(default)]
    pub owner: Option<agena_domain::SessionOwner>,
    pub scope_session_id: Option<i64>,
    #[serde(default)]
    pub relation_kind: SessionRelationKind,
    pub conversation: Option<SessionConversation>,
    #[serde(default)]
    pub prompts: agena_prompt_layers::PromptLayer,
    #[serde(default)]
    pub profile: Option<String>,
    /// The effective role comes from the relation-specific fallback.
    #[serde(default)]
    pub profile_is_default: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub profile_from_bot: bool,
    #[serde(default)]
    pub profile_prompts: Vec<agena_prompt_layers::PromptLayer>,
    #[serde(skip)]
    pub project_instructions_on_demand: bool,
    #[serde(skip)]
    pub preload_skills: Vec<String>,
    #[serde(skip)]
    pub agent_assignment: agena_domain::AgentAssignment,
    #[serde(default)]
    pub max_turns: Option<usize>,
    pub selection: ExecutionSelection,
    pub effective_permission: PermissionConfig,
    pub permission_ceiling: PermissionConfig,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub permission_ceiling_layers: Vec<PermissionConfig>,
    #[serde(default)]
    pub channel_authority: Option<agena_domain::ChannelAuthority>,
    #[serde(skip)]
    pub channel_verifier:
        Option<std::sync::Arc<dyn agena_runtime_contracts::ChannelAccessVerifier>>,
    pub capability_denied_tool_names: BTreeSet<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_tool_allowlist: Option<BTreeSet<String>>,
    pub effective_workspace_root: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub working_directory: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub additional_working_directories: Vec<agena_domain::SessionWorkingDirectory>,
    #[serde(skip)]
    pub execution_settings: Option<(bool, bool)>,
}
impl agena_runtime_contracts::ToolSessionContext for SessionExecutionContext {
    fn is_global(&self) -> bool {
        self.global
    }
    fn session_kind(&self) -> agena_domain::SessionKind {
        if self.global || self.owner.is_some() {
            agena_domain::SessionKind::Bot
        } else {
            agena_domain::SessionKind::Project
        }
    }
    fn relation_kind(&self) -> SessionRelationKind {
        self.relation_kind
    }
    fn conversation(&self) -> Option<&SessionConversation> {
        self.conversation.as_ref()
    }
    fn session_id(&self) -> Option<i64> {
        self.scope_session_id
    }
    fn effective_workspace_root(&self) -> Option<&Path> {
        self.effective_workspace_root.as_deref()
    }
    fn working_directory(&self) -> Option<&Path> {
        self.working_directory.as_deref()
    }
    fn additional_working_directories(&self) -> &[agena_domain::SessionWorkingDirectory] {
        &self.additional_working_directories
    }
    fn effective_permission(&self) -> &PermissionConfig {
        &self.effective_permission
    }
    fn permission_ceiling(&self) -> &PermissionConfig {
        &self.permission_ceiling
    }
    fn permission_ceiling_layers(&self) -> &[PermissionConfig] {
        &self.permission_ceiling_layers
    }
    fn execution_settings(&self) -> Option<(bool, bool)> {
        self.execution_settings
    }
    fn capability_denied_tool_names(&self) -> &BTreeSet<String> {
        &self.capability_denied_tool_names
    }
    fn profile_tool_allowlist(&self) -> Option<&BTreeSet<String>> {
        self.profile_tool_allowlist.as_ref()
    }
    fn channel_authority(&self) -> Option<&agena_domain::ChannelAuthority> {
        self.channel_authority.as_ref()
    }
    fn channel_verifier(
        &self,
    ) -> Option<std::sync::Arc<dyn agena_runtime_contracts::ChannelAccessVerifier>> {
        self.channel_verifier.clone()
    }
}
