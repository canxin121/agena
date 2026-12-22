//! Runtime boundary for externally initiated session tool execution.

use agena_domain::ToolInvocation;
use agena_domain::mcp_app_tools::McpAppViewScope;
use agena_tool::ToolExecutionSummary;
use async_trait::async_trait;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

/// Execution policy for a session-free operator tool invocation.
#[derive(Debug, Clone)]
pub struct OperatorExecutionPolicy {
    /// When true, bypass permission policies, persisted rules, resource guards,
    /// and OS sandbox isolation.
    pub unrestricted: bool,
    /// Whether OS sandbox isolation is enabled when `unrestricted` is false.
    pub sandbox_enabled: bool,
    /// Standalone permission policy replacing the host's session policy when
    /// `unrestricted` is false. When `None`, the host's default executor policy
    /// and persisted workspace/global rules are used.
    pub permission: Option<agena_domain::PermissionConfig>,
    /// When true, `PermissionDecision::Auto` is evaluated by the AI approval
    /// classifier without requiring an interactive session.
    pub allow_auto_classifier: bool,
}

impl OperatorExecutionPolicy {
    /// Returns the default host operator execution policy with the given sandbox setting.
    pub fn host_default(sandbox_enabled: bool) -> Self {
        Self {
            unrestricted: false,
            sandbox_enabled,
            permission: None,
            allow_auto_classifier: false,
        }
    }

    /// Returns an unrestricted operator execution policy with sandboxing disabled.
    pub fn unrestricted() -> Self {
        Self {
            unrestricted: true,
            sandbox_enabled: false,
            permission: None,
            allow_auto_classifier: false,
        }
    }

    /// Returns an operator execution policy bound to an explicit MCP `permission` configuration.
    pub fn mcp_policy(sandbox_enabled: bool, permission: agena_domain::PermissionConfig) -> Self {
        Self {
            unrestricted: false,
            sandbox_enabled,
            permission: Some(permission),
            allow_auto_classifier: true,
        }
    }
}

/// Infrastructure or execution failure for a session-scoped invocation.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
/// Error of a session tool execution.
pub enum SessionToolExecutionError {
    #[error("tool invocation failed: {0}")]
    Execution(String),
}

#[derive(Debug)]
/// Outcome of a session tool execution.
pub enum SessionToolExecutionOutcome {
    Completed(ToolExecutionSummary),
    CapabilityUnavailable(Box<agena_domain::CapabilityUnavailableResult>),
    ToolUnavailable(Box<agena_domain::ToolUnavailableResult>),
}

/// Operator tool execution outcome paired with the raw media attachments
/// produced by the tool (used by HTTP MCP to expose ephemeral media downloads).
#[derive(Debug)]
pub struct OperatorToolExecutionOutcome {
    pub outcome: SessionToolExecutionOutcome,
    pub attachments: Vec<agena_domain::AttachmentItem>,
}

impl OperatorToolExecutionOutcome {
    pub fn into_summary_with_attachments(
        self,
    ) -> (ToolExecutionSummary, Vec<agena_domain::AttachmentItem>) {
        (self.outcome.into_summary(), self.attachments)
    }
}

impl SessionToolExecutionOutcome {
    /// Preserve availability outcomes as a normal tool summary for protocol
    /// surfaces whose contract has only one success envelope (for example
    /// MCP).
    pub fn into_summary(self) -> ToolExecutionSummary {
        match self {
            Self::Completed(summary) => summary,
            Self::CapabilityUnavailable(unavailable) => ToolExecutionSummary {
                title: "Capability unavailable".to_string(),
                summary: unavailable.reason.clone(),
                output_text: format!(
                    "The operation was not executed because the required capability is unavailable: {}",
                    unavailable.reason
                ),
                payload: Some(serde_json::json!({
                    "status": "capability_unavailable",
                    "code": "capability_unavailable",
                    "retryable": unavailable.retryable,
                    "unavailable": unavailable,
                })),
                metadata: [(
                    "agena.outcome".to_string(),
                    "capability_unavailable".to_string(),
                )]
                .into_iter()
                .collect(),
                attachments: Vec::new(),
            },
            Self::ToolUnavailable(unavailable) => ToolExecutionSummary {
                title: "Tool unavailable".to_string(),
                summary: unavailable.reason.clone(),
                output_text: format!(
                    "The operation was not executed because the tool is unavailable: {}",
                    unavailable.reason
                ),
                payload: Some(serde_json::json!({
                    "status": "tool_unavailable",
                    "code": "tool_unavailable",
                    "retryable": unavailable.retryable,
                    "suggestions": unavailable.suggestions,
                    "unavailable": unavailable,
                })),
                metadata: [("agena.outcome".to_string(), "tool_unavailable".to_string())]
                    .into_iter()
                    .collect(),
                attachments: Vec::new(),
            },
        }
    }
}

/// Executes a session-scoped application tool through a runtime-neutral
/// summary contract. Model permission checks do not apply to this surface.
#[async_trait]
/// Service that executes tools within a session.
pub trait SessionToolExecutionService: Send + Sync {
    async fn execute_session_tool(
        &self,
        session_id: i64,
        invocation: ToolInvocation,
    ) -> Result<SessionToolExecutionOutcome, SessionToolExecutionError>;

    /// Run under the live session policy, including current rules and sandbox
    /// limits. A call without an interaction slot must already be authorized.
    async fn execute_authorized_session_tool(
        &self,
        _session_id: i64,
        _invocation: ToolInvocation,
    ) -> Result<ToolExecutionSummary, SessionToolExecutionError> {
        Err(SessionToolExecutionError::Execution(
            "Authorized session tools are unavailable.".into(),
        ))
    }

    /// Run an authenticated MCP App request under current session permissions.
    async fn execute_mcp_app_tool(
        &self,
        _session_id: i64,
        _invocation: ToolInvocation,
    ) -> Result<ToolExecutionSummary, SessionToolExecutionError> {
        Err(SessionToolExecutionError::Execution(
            "MCP Apps are unavailable.".into(),
        ))
    }

    /// Run an App's own sampling request and return the approved MCP result.
    async fn sample_mcp_app(
        &self,
        _scope: McpAppViewScope,
        _params: serde_json::Value,
        _cancellation: CancellationToken,
    ) -> agena_mcp_client::McpResult<serde_json::Value> {
        Err(agena_mcp_client::McpError::SamplingUnsupported)
    }

    fn mcp_app_views(&self) -> Option<Arc<crate::McpAppViews>> {
        None
    }
}
