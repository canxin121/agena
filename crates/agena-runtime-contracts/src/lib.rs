//! # agena-runtime-contracts
//!
//! Stable, runtime-neutral values and ports shared by feature crates.
//!
//! This crate is intentionally small. Concrete runtime services and
//! application composition belong to their owning crates.
//!
//! It defines the shared authorization, identity, part, permission, and
//! provider-state surfaces ([`authorization`], [`identity`], [`part`],
//! [`permission`], [`provider_state`]), shell command classification
//! ([`command_class`]), and typed transcript part payloads
//! ([`part_content`]), plus cross-cutting contracts such as
//! [`ToolSessionContext`], [`ChannelAccessVerifier`],
//! [`RuntimeRequestContext`], [`NeutralToolExecutionResult`], and
//! [`ConfigSnapshot`].

use serde::{Deserialize, Serialize};

pub mod authorization;
pub mod command_class;
pub mod identity;
pub mod part;
pub mod part_content;
pub mod permission;
pub mod provider_state;

pub use part::*;
pub use provider_state::PartProviderState;

/// Verifies that a session's channel authority is permitted to execute tools.
#[async_trait::async_trait]
pub trait ChannelAccessVerifier: std::fmt::Debug + Send + Sync {
    /// Validate the supplied channel authority, returning an error reason when denied.
    async fn authorize(&self, authority: &agena_domain::ChannelAuthority) -> Result<(), String>;
}

/// Session state needed by tool execution, kept as a neutral port so neither
/// the tool executor nor session core depends on the other's implementation.
pub trait ToolSessionContext {
    /// True for a trusted session with no project workspace.
    fn is_global(&self) -> bool {
        false
    }
    /// The conversation kind this execution serves.
    ///
    /// Derived from [`Self::is_global`] by default. Contexts with explicit Bot
    /// ownership override this so an external Bot conversation keeps its kind
    /// even when it runs in a private channel workspace.
    fn session_kind(&self) -> agena_domain::SessionKind {
        if self.is_global() {
            agena_domain::SessionKind::Bot
        } else {
            agena_domain::SessionKind::Project
        }
    }
    /// Whether this session is a root conversation or a delegated subagent.
    fn relation_kind(&self) -> agena_domain::SessionRelationKind {
        agena_domain::SessionRelationKind::Root
    }
    /// Optional conversation metadata describing the active session mode.
    fn conversation(&self) -> Option<&agena_domain::SessionConversation> {
        None
    }
    /// Runtime-only session identity used to select plugin-scoped capability
    /// overlays. Implementations backed by portable policy/config values may
    /// leave this absent; callers then see only global plugin capabilities.
    fn session_id(&self) -> Option<i64> {
        None
    }
    /// Effective workspace root directory for relative path resolution, if any.
    fn effective_workspace_root(&self) -> Option<&std::path::Path>;
    /// Additional registered working directories accessible to this session.
    fn additional_working_directories(&self) -> &[agena_domain::SessionWorkingDirectory] {
        &[]
    }
    /// Effective permission configuration applied to tool invocations in this session.
    fn effective_permission(&self) -> &authorization::PermissionConfig;
    /// Upper-bound permission ceiling that effective permissions cannot exceed.
    fn permission_ceiling(&self) -> &authorization::PermissionConfig;
    /// Independent permission ceiling layers intersected during authorization.
    fn permission_ceiling_layers(&self) -> &[authorization::PermissionConfig] {
        &[]
    }
    /// Optional per-workspace execution settings `(sandbox_enabled, resource_guard)`
    /// overriding the server's startup workspace when a session belongs to
    /// another registered workspace.
    fn execution_settings(&self) -> Option<(bool, bool)> {
        None
    }
    /// Tool names unconditionally denied by the session's capability configuration.
    fn capability_denied_tool_names(&self) -> &std::collections::BTreeSet<String>;
    /// Optional channel authority bound to this session for external messaging channels.
    fn channel_authority(&self) -> Option<&agena_domain::ChannelAuthority> {
        None
    }
    /// Optional verifier used to authorize [`Self::channel_authority`] at runtime.
    fn channel_verifier(&self) -> Option<std::sync::Arc<dyn ChannelAccessVerifier>> {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// Context of a runtime request.
pub struct RuntimeRequestContext {
    pub request_id: String,
    pub cancellation_key: Option<String>,
}

impl RuntimeRequestContext {
    /// Create a request context with the given `request_id` and no cancellation key.
    pub fn new(request_id: impl Into<String>) -> Self {
        Self {
            request_id: request_id.into(),
            cancellation_key: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
/// Provider-neutral result of executing a tool.
pub struct NeutralToolExecutionResult {
    pub tool_name: String,
    pub output: serde_json::Value,
    pub is_error: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// Binding of a tool to a plugin and its method.
pub struct PluginToolBinding {
    pub plugin_id: String,
    pub tool_name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// An invocation of a plugin method.
pub struct PluginInvocation {
    pub plugin_id: String,
    pub method: String,
    pub request_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
/// A snapshot of configuration affecting a run.
pub struct ConfigSnapshot {
    pub source: String,
    pub revision: Option<String>,
}
