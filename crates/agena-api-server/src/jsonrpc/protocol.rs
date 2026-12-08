//! JSON-RPC 2.0 wire types, envelopes, and method parameter/result payloads.

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// JSON-RPC protocol version string (`"2.0"`).
pub const JSONRPC_VERSION: &str = "2.0";

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(untagged)]
/// Identifier of a JSON-RPC request.
pub enum RequestId {
    Number(i64),
    String(String),
}

impl From<i64> for RequestId {
    fn from(value: i64) -> Self {
        Self::Number(value)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
/// A JSON-RPC request.
pub struct JsonRpcRequest {
    pub jsonrpc: String,
    pub id: RequestId,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
/// A JSON-RPC notification.
pub struct JsonRpcNotification {
    pub jsonrpc: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
/// A JSON-RPC error object.
pub struct JsonRpcError {
    pub code: i64,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
/// A JSON-RPC response.
pub struct JsonRpcResponse {
    pub jsonrpc: String,
    pub id: RequestId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<JsonRpcError>,
}

#[derive(Debug, Clone, PartialEq)]
/// A message received by the JSON-RPC server.
pub enum InboundMessage {
    Request(JsonRpcRequest),
    Notification(JsonRpcNotification),
    Response(JsonRpcResponse),
}

impl InboundMessage {
    /// Classifies a parsed JSON value into a JSON-RPC request, notification, or response.
    pub fn from_value(value: Value) -> Result<Self, serde_json::Error> {
        let has_method = value.get("method").is_some();
        let has_id = value.get("id").is_some();
        if has_method && has_id {
            Ok(Self::Request(serde_json::from_value(value)?))
        } else if has_method {
            Ok(Self::Notification(serde_json::from_value(value)?))
        } else {
            Ok(Self::Response(serde_json::from_value(value)?))
        }
    }
}

/// Canonical JSON-RPC method name constants supported by `AppServer`.
pub mod method {
    /// Method name for creating a new session.
    pub const SESSION_CREATE: &str = "session/create";
    /// Method name for submitting a prompt run to a session.
    pub const MESSAGE_SUBMIT: &str = "message/submit";
    /// Method name for answering a pending permission prompt.
    pub const PERMISSION_REPLY: &str = "permission/reply";
    /// Method name for listing sessions.
    pub const SESSIONS_LIST: &str = "sessions/list";
    /// Method name for reading ordered session parts.
    pub const PARTS_READ: &str = "parts/read";
    /// Method name for reading structured content pages.
    pub const CONTENT_READ: &str = "content/read";
    /// Method name for reading plain-text content pages.
    pub const CONTENT_TEXT_READ: &str = "content/text/read";
    /// Method name for cancelling an active run.
    pub const RUN_CANCEL: &str = "run/cancel";
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
/// Params of the create-session method.
pub struct CreateSessionParams {
    #[serde(default)]
    pub profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Defaults to automatic naming when no explicit title was supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_title: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_session_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
/// Result of the create-session method.
pub struct CreateSessionResult {
    pub session_id: i64,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
/// Params of the submit-message method.
pub struct SubmitRunParams {
    pub session_id: i64,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
/// Stable command receipt. Accepted execution identity is independent of
/// any Part window; Parts are queried through `parts/read`.
pub struct SubmitRunResult {
    pub session_id: i64,
    pub receipt: Option<agena_api::resource::SessionExecutionReceiptResource>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
/// Params of the permission-reply method.
pub struct PermissionReplyParams {
    pub session_id: i64,
    pub request_id: String,
    pub decision: PermissionDecision,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remember: Option<PermissionRememberScope>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
/// Decision of a permission reply.
pub enum PermissionDecision {
    Allow,
    Deny,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
/// Scope remembered for a permission decision.
pub enum PermissionRememberScope {
    Session,
    Workspace,
    Global,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
/// Result of the permission-reply method.
pub struct PermissionReplyResult {
    pub session_id: i64,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
/// Params of the list-sessions method.
pub struct ListSessionsParams {
    #[serde(default)]
    pub offset: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
/// One session in a session listing.
pub struct SessionListItem {
    pub session_id: i64,
    pub title: String,
    pub status: String,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
/// Result of the list-sessions method.
pub struct ListSessionsResult {
    pub sessions: Vec<SessionListItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
/// Params of the cancel-run method.
pub struct CancelRunParams {
    pub session_id: i64,
    #[serde(default)]
    pub execution_id: Option<agena_domain::ExecutionId>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
/// Result of the cancel-run method.
pub struct CancelRunResult {
    pub session_id: i64,
    pub result: agena_domain::CancellationOutcome,
}
