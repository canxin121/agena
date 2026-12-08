use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Filesystem layout for a delegated run.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum AgentIsolation {
    /// Shares the parent session's workspace directory directly.
    #[default]
    Shared,
    /// Runs inside an isolated Git worktree branched from the workspace.
    Worktree,
}

/// Git worktree metadata allocated for an isolated delegated agent run.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AgentWorktree {
    pub path: PathBuf,
    pub source_path: PathBuf,
    pub branch: String,
    pub base_commit: String,
}

/// Optional isolation and verification parameters assigned to a delegated agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct AgentAssignment {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub worktree: Option<AgentWorktree>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub verification_commands: Vec<String>,
}

impl AgentAssignment {
    /// Returns `true` when neither a worktree nor verification commands are configured.
    pub fn is_empty(&self) -> bool {
        self.worktree.is_none() && self.verification_commands.is_empty()
    }
}

/// Lifecycle status of an agent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum AgentStatus {
    #[default]
    Created,
    Running,
    Completed,
    Failed,
    Cancelled,
    TimedOut,
    Interrupted,
}

impl AsRef<str> for AgentStatus {
    fn as_ref(&self) -> &str {
        match self {
            Self::Created => "created",
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::TimedOut => "timed_out",
            Self::Interrupted => "interrupted",
        }
    }
}

impl AgentStatus {
    /// Parses a snake_case status string into an `AgentStatus`.
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim() {
            "created" => Some(Self::Created),
            "running" => Some(Self::Running),
            "completed" => Some(Self::Completed),
            "failed" => Some(Self::Failed),
            "cancelled" => Some(Self::Cancelled),
            "timed_out" => Some(Self::TimedOut),
            "interrupted" => Some(Self::Interrupted),
            _ => None,
        }
    }

    /// Returns `true` once the agent is no longer created or running.
    pub const fn is_terminal(self) -> bool {
        !matches!(self, Self::Created | Self::Running)
    }
}

/// Domain meaning of a session's immutable parent edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum SessionRelationKind {
    /// Top-level session with no parent.
    #[default]
    Root,
    /// General child session derived from a parent session.
    Child,
    /// Branched copy of a parent session's history.
    Fork,
    /// Session created by rewinding a parent session to an earlier point.
    Rewind,
    /// Delegated subagent session spawned by a parent session.
    Subagent,
}

/// How a rewind treats the session it was requested on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum RewindMode {
    /// Keep the source session and create a branch before the message.
    #[default]
    Fork,
    /// Remove the message and everything after it from this session.
    InPlace,
}

impl SessionRelationKind {
    /// Returns the canonical snake_case representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Root => "root",
            Self::Child => "child",
            Self::Fork => "fork",
            Self::Rewind => "rewind",
            Self::Subagent => "subagent",
        }
    }

    /// Parses a canonical snake_case relation kind string.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "root" => Some(Self::Root),
            "child" => Some(Self::Child),
            "fork" => Some(Self::Fork),
            "rewind" => Some(Self::Rewind),
            "subagent" => Some(Self::Subagent),
            _ => None,
        }
    }

    /// Returns `true` if this relation represents a delegated subagent.
    pub const fn is_subagent(self) -> bool {
        matches!(self, Self::Subagent)
    }
}

/// Visibility/readiness status for a persisted session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum SessionLifecycleState {
    Creating,
    #[default]
    Ready,
    Failed,
}

impl SessionLifecycleState {
    /// Returns the canonical snake_case representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Creating => "creating",
            Self::Ready => "ready",
            Self::Failed => "failed",
        }
    }

    /// Parses a canonical snake_case lifecycle state string.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "creating" => Some(Self::Creating),
            "ready" => Some(Self::Ready),
            "failed" => Some(Self::Failed),
            _ => None,
        }
    }
}

/// The single client-facing processing state of a session.
///
/// Storage derives this state from current kernel execution facts and pending
/// interactions. API projections and TUI/CLI/Web consumers share the same
/// vocabulary; database ownership and recovery remain kernel responsibilities.

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum SessionStateKind {
    /// `sessions.lifecycle_state = creating` — not yet usable.
    Creating,
    /// No in-flight run, no pending interaction.
    #[default]
    Ready,
    /// A run marker is in flight: this server is executing a response.
    Running,
    /// An in-flight `tool_call` with unanswered `user_input` gates the session.
    AwaitingInteraction,
    /// Lifecycle failed, or the last run terminally failed and is not resumable.
    Failed,
}

impl SessionStateKind {
    /// Every kind, in derivation precedence order.
    pub const ALL: [Self; 5] = [
        Self::Creating,
        Self::Ready,
        Self::Running,
        Self::AwaitingInteraction,
        Self::Failed,
    ];

    /// Returns the canonical snake_case representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Creating => "creating",
            Self::Ready => "ready",
            Self::Running => "running",
            Self::AwaitingInteraction => "awaiting_interaction",
            Self::Failed => "failed",
        }
    }

    /// Parses a canonical snake_case session state string.
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|candidate| candidate.as_str() == value)
    }

    /// True only while a durable run is still executing.
    pub const fn is_busy(self) -> bool {
        matches!(self, Self::Running)
    }

    /// Kinds that always need user attention: paused on user input, or
    /// terminally failed. `Running` is not included because its attention
    /// depends on pending requests.
    pub const fn is_attention(self) -> bool {
        matches!(self, Self::AwaitingInteraction | Self::Failed)
    }

    /// Returns `true` when the session is in the terminal `Failed` state.
    pub const fn is_failed(self) -> bool {
        matches!(self, Self::Failed)
    }
}

/// Persistent state of a session's execution workflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema, Default)]
#[serde(rename_all = "snake_case")]
pub enum WorkflowState {
    /// Idle with no pending tool calls or user interactions.
    #[default]
    Quiescent,
    /// Waiting for one or more tool invocations to finish.
    ToolPending,
    /// Paused awaiting an interactive permission or user-input reply.
    AwaitingInteraction,
}
