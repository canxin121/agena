//! External MCP connection management contracts shared by clients and plugins.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// These tool result metadata fields are reserved for the authenticated UI.
pub const APP_METADATA_KEY: &str = "agena.mcp.app";
/// Reserved metadata key carrying MCP App result metadata for the UI.
pub const APP_RESULT_METADATA_KEY: &str = "agena.mcp.app.result_meta";

/// Configuration scope where an external MCP connection is stored.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpConnectionScope {
    Global,
    #[default]
    Workspace,
}

/// Compact status summary for one configured external MCP server connection.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpConnectionSummary {
    pub id: String,
    pub name: String,
    pub scope: McpConnectionScope,
    pub transport: String,
    pub enabled: bool,
    pub effective: bool,
    pub state: String,
    pub tool_count: usize,
    pub revision: String,
    pub error: Option<String>,
}

/// Full configuration, capabilities, and OAuth health for an external MCP connection.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpConnectionDetail {
    #[serde(flatten)]
    pub summary: McpConnectionSummary,
    pub config: Value,
    pub secret_paths: Vec<String>,
    pub protocol_version: Option<String>,
    pub server_info: Option<Value>,
    pub capabilities: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    pub oauth_health: Option<Value>,
}

/// Listing of all configured external MCP connections and their config file locations.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpConnectionCatalog {
    pub connections: Vec<McpConnectionSummary>,
    pub workspace_root: String,
    pub global_path: String,
    pub workspace_path: String,
    pub bridge_enabled: bool,
}

/// Outcome of creating, updating, toggling, or deleting an MCP connection.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpMutationResult {
    pub saved: bool,
    pub connection: Option<McpConnectionDetail>,
    pub warning: Option<String>,
    pub reload_task_id: Option<String>,
}

/// Diagnostic result of testing connectivity and tool discovery for an MCP server.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpTestResult {
    pub ok: bool,
    pub elapsed_ms: u64,
    pub tool_count: usize,
    pub protocol_version: Option<String>,
    pub server_info: Option<Value>,
    pub capabilities: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub instructions: Option<String>,
    pub error: Option<String>,
}

/// Paginated list of tools, resources, or prompts exposed by an MCP server.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpCapabilityPage {
    pub kind: String,
    pub items: Vec<Value>,
    pub next_cursor: Option<String>,
}

/// One candidate server entry parsed during an MCP configuration import preview.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpImportCandidate {
    pub name: String,
    pub config: Value,
    pub secret_paths: Vec<String>,
    pub valid: bool,
    pub errors: Vec<String>,
    pub conflict: bool,
}

/// Preview of validated MCP server candidates ready for import.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpImportPreview {
    pub revision: String,
    pub candidates: Vec<McpImportCandidate>,
    pub errors: Vec<String>,
}

/// Result of applying an MCP server import batch.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpImportResult {
    pub installed: Vec<McpConnectionSummary>,
    pub warning: Option<String>,
    pub reload_task_id: Option<String>,
}

/// Request payload to create a new external MCP connection.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpConnectionCreateRequest {
    pub name: String,
    #[serde(default)]
    pub scope: McpConnectionScope,
    pub config: Value,
}

/// Request payload to update an existing MCP connection with optimistic concurrency.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpConnectionUpdateRequest {
    pub config: Value,
    #[serde(default)]
    pub preserve_secrets: Vec<String>,
    pub expected_revision: String,
}

/// Request payload to enable or disable an MCP connection.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpConnectionEnabledRequest {
    pub enabled: bool,
    pub expected_revision: String,
}

/// Request payload to toggle the MCP bridge for a configuration scope.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpBridgeEnabledRequest {
    pub enabled: bool,
    #[serde(default)]
    pub scope: McpConnectionScope,
}

/// Request payload to preview importing MCP servers from an external config document.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpImportPreviewRequest {
    #[serde(default)]
    pub scope: McpConnectionScope,
    pub document: Value,
}

/// Request payload to import selected MCP servers from an external config document.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpImportRequest {
    #[serde(default)]
    pub scope: McpConnectionScope,
    pub document: Value,
    pub selected: Vec<String>,
    #[serde(default)]
    pub replace: bool,
    pub expected_revision: String,
}

/// Request payload supplying a static bearer token for an MCP connection.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpCredentialRequest {
    pub token: String,
}

/// Request payload to initiate an OAuth authorization-code flow for an MCP server.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpOAuthStartRequest {
    pub redirect_uri: String,
}

/// Request payload to complete an OAuth authorization-code flow from its callback URL.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpOAuthCompleteRequest {
    pub flow_id: String,
    pub callback_url: String,
}

/// Authorization URL and flow identifier returned when starting an OAuth code flow.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpOAuthStart {
    pub flow_id: String,
    pub authorization_url: String,
    pub expires_at: String,
}

/// Verification URI and user code returned when starting an OAuth device flow.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpOAuthDeviceStart {
    pub flow_id: String,
    pub verification_uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verification_uri_complete: Option<String>,
    pub user_code: String,
    pub expires_at: String,
    pub interval_secs: u64,
}

/// Request payload to poll an in-progress OAuth device authorization flow.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpOAuthDevicePollRequest {
    pub flow_id: String,
}

/// Current status of an OAuth device authorization poll.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpOAuthDevicePollStatus {
    Pending,
    SlowDown,
    Authorized,
    Denied,
    Expired,
}

/// Result of polling an OAuth device authorization flow.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpOAuthDevicePollResult {
    pub status: McpOAuthDevicePollStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_secs: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connection: Option<McpConnectionDetail>,
}

/// Request payload to read an MCP resource by URI.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpResourceReadRequest {
    pub uri: String,
}

/// Request payload to retrieve a named MCP prompt with arguments.
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpPromptGetRequest {
    pub name: String,
    #[serde(default)]
    pub arguments: serde_json::Map<String, Value>,
}

/// Transport mechanism backing a persisted asynchronous MCP task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpTaskTransportKind {
    Stdio,
    Http,
}

/// Lifecycle status of a persisted asynchronous MCP task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpPersistedTaskStatus {
    Working,
    InputRequired,
    Completed,
    Failed,
    Cancelled,
    Interrupted,
}

impl McpPersistedTaskStatus {
    /// Returns `true` when the task is no longer working or awaiting input.
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::Interrupted
        )
    }
}

/// Durable record of an asynchronous MCP server task.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct McpPersistedTask {
    pub local_id: String,
    pub server: String,
    /// Internal MCP server task identifier; cleared before public projection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server_task_id: Option<String>,
    pub tool_name: String,
    pub transport: McpTaskTransportKind,
    pub protocol: String,
    pub status: McpPersistedTaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status_message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub poll_interval_ms: Option<u64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl McpPersistedTask {
    /// Return a sanitized projection that never leaks raw server task IDs.
    pub fn public_view(&self) -> Self {
        let mut copy = self.clone();
        copy.server_task_id = None;
        copy
    }
}

/// Response payload listing persisted asynchronous MCP tasks.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct McpTaskListResponse {
    pub tasks: Vec<McpPersistedTask>,
}
