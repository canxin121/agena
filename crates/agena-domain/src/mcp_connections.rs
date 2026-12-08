//! External MCP connection management contracts shared by clients and plugins.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// These tool result metadata fields are reserved for the authenticated UI.
pub const APP_METADATA_KEY: &str = "agena.mcp.app";
pub const APP_RESULT_METADATA_KEY: &str = "agena.mcp.app.result_meta";

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpConnectionScope {
    Global,
    #[default]
    Workspace,
}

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

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpConnectionCatalog {
    pub connections: Vec<McpConnectionSummary>,
    pub workspace_root: String,
    pub global_path: String,
    pub workspace_path: String,
    pub bridge_enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpMutationResult {
    pub saved: bool,
    pub connection: Option<McpConnectionDetail>,
    pub warning: Option<String>,
    pub reload_task_id: Option<String>,
}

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

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpCapabilityPage {
    pub kind: String,
    pub items: Vec<Value>,
    pub next_cursor: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpImportCandidate {
    pub name: String,
    pub config: Value,
    pub secret_paths: Vec<String>,
    pub valid: bool,
    pub errors: Vec<String>,
    pub conflict: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpImportPreview {
    pub revision: String,
    pub candidates: Vec<McpImportCandidate>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpImportResult {
    pub installed: Vec<McpConnectionSummary>,
    pub warning: Option<String>,
    pub reload_task_id: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpConnectionCreateRequest {
    pub name: String,
    #[serde(default)]
    pub scope: McpConnectionScope,
    pub config: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpConnectionUpdateRequest {
    pub config: Value,
    #[serde(default)]
    pub preserve_secrets: Vec<String>,
    pub expected_revision: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpConnectionEnabledRequest {
    pub enabled: bool,
    pub expected_revision: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpBridgeEnabledRequest {
    pub enabled: bool,
    #[serde(default)]
    pub scope: McpConnectionScope,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpImportPreviewRequest {
    #[serde(default)]
    pub scope: McpConnectionScope,
    pub document: Value,
}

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

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpCredentialRequest {
    pub token: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpOAuthStartRequest {
    pub redirect_uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpOAuthCompleteRequest {
    pub flow_id: String,
    pub callback_url: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
pub struct McpOAuthStart {
    pub flow_id: String,
    pub authorization_url: String,
    pub expires_at: String,
}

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

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpOAuthDevicePollRequest {
    pub flow_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpOAuthDevicePollStatus {
    Pending,
    SlowDown,
    Authorized,
    Denied,
    Expired,
}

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

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpResourceReadRequest {
    pub uri: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct McpPromptGetRequest {
    pub name: String,
    #[serde(default)]
    pub arguments: serde_json::Map<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum McpTaskTransportKind {
    Stdio,
    Http,
}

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
    pub const fn is_terminal(self) -> bool {
        matches!(
            self,
            Self::Completed | Self::Failed | Self::Cancelled | Self::Interrupted
        )
    }
}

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

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct McpTaskListResponse {
    pub tasks: Vec<McpPersistedTask>,
}
