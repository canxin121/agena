use serde::{Deserialize, Serialize};
use strum::{AsRefStr, Display, EnumString};

/// Policy outcome for an action that may require user permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionMode {
    /// Permit the action without prompting.
    Allow,
    /// Delegate the decision to the configured automatic-approval classifier.
    Auto,
    /// Pause and prompt the user for an interactive decision.
    Ask,
    /// Reject the action unconditionally.
    Deny,
}

/// Persistence scope for a permission decision.
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, AsRefStr, Display, EnumString,
)]
#[serde(rename_all = "snake_case")]
#[strum(serialize_all = "snake_case")]
pub enum PermissionScope {
    /// Applies only to the current session.
    Session,
    /// Applies across all sessions in the current workspace.
    Workspace,
    /// Applies globally across all workspaces in the instance.
    Global,
}

/// A user's answer to an interactive permission request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionReplyKind {
    /// Approve only this single request.
    AllowOnce,
    /// Approve this request and persist an allow rule for future matches.
    AllowAlways,
    /// Decline only this single request.
    DenyOnce,
    /// Decline this request and persist a deny rule for future matches.
    DenyAlways,
    /// Ask the automatic-approval classifier to decide this request. The
    /// runtime records the complete reply together with the classifier's
    /// resolved allow/deny outcome in the same interaction decision.
    AutoApprove,
}
