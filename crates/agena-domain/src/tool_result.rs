use serde::{Deserialize, Serialize};

/// Lifecycle state of a canonical tool call.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ToolResultState {
    /// Queued and awaiting dispatch or approval.
    #[default]
    Pending,
    /// Currently executing.
    Running,
    /// Finished successfully.
    Completed,
    /// No tool side effect was started because an effective permission rule
    /// explicitly prohibited the invocation.
    PolicyDenied,
    /// No tool side effect was started because the user declined a pending
    /// permission request.
    UserDeclined,
    /// Blocked by a hard runtime, profile, or platform capability boundary.
    CapabilityUnavailable,
    /// Requested tool is not registered or loaded in the current session.
    ToolUnavailable,
    /// Execution failed with a runtime or tool error.
    Failed,
    /// Cancelled before completion.
    Cancelled,
}

impl ToolResultState {
    /// Serde helper returning `true` when `value` is `ToolResultState::Pending`.
    pub const fn is_pending(value: &Self) -> bool {
        matches!(value, Self::Pending)
    }
}
