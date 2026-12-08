use serde::{Deserialize, Serialize};

use crate::PermissionScope;

/// Structured decision input for the permission pipeline. Unlike
/// [`PermissionAction`] (the wire/UI contract), an `ActionSpec` carries the
/// resolved decision inputs: the tool name plus its command qualifier, or a
/// concrete path/network target.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ActionSpec {
    /// Tool invocation, optionally qualified by a shell command string.
    Tool {
        tool_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        command: Option<String>,
    },
    /// Filesystem read or write access against a concrete target path.
    Path {
        access: String,
        workspace_root: String,
        target: String,
    },
    /// Network access to a resolved host and optional port.
    Network {
        target: String,
        host: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        port: Option<u16>,
    },
}

impl ActionSpec {
    /// Converts a wire/UI `PermissionAction` into its structured `ActionSpec`.
    pub fn from_action(action: &PermissionAction) -> Self {
        match action {
            PermissionAction::Tool {
                tool_name,
                qualifier,
            } => Self::Tool {
                tool_name: tool_name.clone(),
                command: qualifier.clone(),
            },
            PermissionAction::PathAccess {
                access_kind,
                workspace_root,
                target_path,
            } => Self::Path {
                access: access_kind.clone(),
                workspace_root: workspace_root.clone(),
                target: target_path.clone(),
            },
            PermissionAction::NetworkAccess { target, host, port } => Self::Network {
                target: target.clone(),
                host: host.clone(),
                port: *port,
            },
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
/// The action a permission request is about (tool call, path, network, ...).
pub enum PermissionAction {
    /// Invocation of a named tool, with an optional command or target qualifier.
    Tool {
        tool_name: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        qualifier: Option<String>,
    },
    /// Filesystem access to a target path relative to a workspace root.
    PathAccess {
        access_kind: String,
        workspace_root: String,
        target_path: String,
    },
    /// Outbound or inbound network access to a host and optional port.
    NetworkAccess {
        target: String,
        host: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        port: Option<u16>,
    },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Source of a policy decision step.
pub enum PolicySourceKind {
    /// Static configuration from user, workspace, or built-in defaults.
    StaticPolicy,
    /// User-persisted allow/deny rule.
    PersistedRule,
    /// Advisory recommendation contributed by a plugin.
    PluginAdvice,
    /// Administrator-managed policy ceiling.
    ManagedPolicy,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// One step in a permission decision trace.
pub struct DecisionTraceStep {
    pub source_kind: PolicySourceKind,
    pub summary: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<PermissionScope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operator: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
/// Full trace of a permission decision.
pub struct DecisionTrace {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub steps: Vec<DecisionTraceStep>,
}
