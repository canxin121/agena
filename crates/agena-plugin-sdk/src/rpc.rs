//! JSON-RPC 2.0 envelopes shared between SDK and host. Method names live as
//! constants in [`method`] so both sides agree on a single source of truth.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::host_api::HostCallbackContext;

pub const PROTOCOL_VERSION: u32 = 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
/// A JSON-RPC request.
pub struct Request {
    pub jsonrpc: JsonRpcVersion,
    pub id: RequestId,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
    /// Host-issued callback authority for the lifetime of this Host→Plugin
    /// request. Requests that do not need callback authority omit it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context: Option<HostCallbackContext>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// A JSON-RPC notification.
pub struct Notification {
    pub jsonrpc: JsonRpcVersion,
    pub method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// A JSON-RPC response.
pub struct Response {
    pub jsonrpc: JsonRpcVersion,
    pub id: RequestId,
    #[serde(flatten)]
    pub payload: ResponsePayload,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
/// Payload of a JSON-RPC response.
pub enum ResponsePayload {
    Ok { result: Value },
    Err { error: ErrorObject },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// A JSON-RPC error object.
pub struct ErrorObject {
    pub code: i32,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Marker for the JSON-RPC version field.
pub struct JsonRpcVersion;

impl Default for JsonRpcVersion {
    fn default() -> Self {
        JsonRpcVersion
    }
}

impl Serialize for JsonRpcVersion {
    fn serialize<S: serde::Serializer>(&self, ser: S) -> std::result::Result<S::Ok, S::Error> {
        ser.serialize_str("2.0")
    }
}

impl<'de> Deserialize<'de> for JsonRpcVersion {
    fn deserialize<D: serde::Deserializer<'de>>(de: D) -> std::result::Result<Self, D::Error> {
        let s = String::deserialize(de)?;
        if s == "2.0" {
            Ok(JsonRpcVersion)
        } else {
            Err(serde::de::Error::custom("jsonrpc must be 2.0"))
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(untagged)]
/// Identifier of a JSON-RPC request.
pub enum RequestId {
    Num(i64),
    Str(String),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelRequest {
    pub id: RequestId,
}

impl From<i64> for RequestId {
    fn from(v: i64) -> Self {
        RequestId::Num(v)
    }
}

/// Either side of the wire receives a [`Frame`] and must demux it.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Frame {
    Request(Request),
    Response(Response),
    Notification(Notification),
}

/// JSON-RPC error code ranges. Custom agena codes live in -33xxx.
pub mod codes {
    pub const REQUEST_CANCELLED: i32 = -32800;
    pub const PARSE_ERROR: i32 = -32700;
    pub const INVALID_REQUEST: i32 = -32600;
    pub const METHOD_NOT_FOUND: i32 = -32601;
    pub const INVALID_PARAMS: i32 = -32602;
    pub const INTERNAL_ERROR: i32 = -32603;

    pub const PLUGIN_GENERIC: i32 = -33001;
    pub const PLUGIN_TIMEOUT: i32 = -33002;
    pub const PLUGIN_NOT_IMPLEMENTED: i32 = -33003;
    pub const PLUGIN_INVALID_PARAMS: i32 = -33004;
    pub const PLUGIN_DISCONNECTED: i32 = -33005;
    pub const PLUGIN_PANICKED: i32 = -33006;
    pub const HOST_UNAVAILABLE: i32 = -33007;
    pub const POLICY_DENIED: i32 = -33009;
    pub const USER_DECLINED: i32 = -33010;
    pub const CAPABILITY_UNAVAILABLE: i32 = -33011;
    pub const TOOL_UNAVAILABLE: i32 = -33012;
}

/// Method-name constants. **Both sides** import from here.
pub mod method {
    pub const CANCEL_REQUEST: &str = "$/cancelRequest";
    // host -> plugin
    pub const META_INIT: &str = "meta/init";
    pub const META_READY: &str = "meta/ready";
    pub const META_SHUTDOWN: &str = "meta/shutdown";
    pub const META_MANIFEST: &str = "meta/manifest";
    pub const META_PING: &str = "meta/ping";
    /// HTTP-only atomic update of a retained plugin's callback destination.
    pub const META_HOST_REBIND: &str = "meta/host.rebind";
    /// HTTP-only retained-instance callback generation registration.
    pub const META_HOST_FORK: &str = "meta/host.fork";
    /// HTTP-only retirement of one registered callback generation.
    pub const META_HOST_RETIRE: &str = "meta/host.retire";
    pub const META_HTTP_STATE: &str = "meta/http.state";

    pub const HOOK_TOOL_BEFORE: &str = "hooks/tool.before";
    pub const HOOK_TOOL_AFTER: &str = "hooks/tool.after";
    pub const HOOK_TOOL_BATCH_AFTER: &str = "hooks/tool.batch.after";
    pub const HOOK_TOOL_RENDER: &str = "hooks/tool.render";
    pub const HOOK_TOOL_INVOKE: &str = "hooks/tool.invoke";
    pub const HOOK_TOOL_INVOKE_STREAM: &str = "hooks/tool.invoke.stream";
    pub const COMMAND_INVOKE: &str = "command/invoke";
    pub const SERVICE_INVOKE: &str = "service/invoke";
    /// Notification: plugin → host, one chunk in an open stream.
    pub const TOOL_STREAM_CHUNK: &str = "tool.stream.chunk";
    /// Notification: plugin → host, terminal frame in a stream.
    pub const TOOL_STREAM_END: &str = "tool.stream.end";
    /// Notification: plugin → host, stream finished with an error.
    pub const TOOL_STREAM_ERROR: &str = "tool.stream.error";
    pub const HOOK_CHAT_MESSAGE: &str = "hooks/chat.message";
    pub const HOOK_CHAT_PARAMS: &str = "hooks/chat.params";
    pub const HOOK_CHAT_HEADERS: &str = "hooks/chat.headers";
    pub const HOOK_CHAT_SYSTEM_TRANSFORM: &str = "hooks/chat.system";
    pub const HOOK_PROVIDER_LIST: &str = "hooks/provider.list";
    pub const HOOK_NOTIFICATION: &str = "hooks/notification";
    pub const HOOK_COMMAND_BEFORE: &str = "hooks/shell.before";
    pub const HOOK_SHELL_ENV: &str = "hooks/shell.env";
    pub const HOOK_CONFIG: &str = "hooks/config.resolved";
    pub const HOOK_SESSION_START: &str = "hooks/session.start";
    pub const HOOK_SESSION_END: &str = "hooks/session.end";
    pub const HOOK_SESSION_FILE_CHANGED: &str = "hooks/session.file.changed";
    pub const HOOK_SESSION_CWD_CHANGED: &str = "hooks/session.cwd.changed";
    pub const HOOK_IMPORTED_INSTRUCTIONS_LOADED: &str = "hooks/instructions.loaded";
    pub const HOOK_IMPORTED_MESSAGE_DISPLAY: &str = "hooks/message.display";
    pub const HOOK_IMPORTED_CONFIG_CHANGE: &str = "hooks/config.change";
    pub const HOOK_IMPORTED_DIRECTORY_ADDED: &str = "hooks/directory.added";
    pub const HOOK_IMPORTED_SESSION_SETUP: &str = "hooks/session.setup";
    pub const HOOK_IMPORTED_TASK_BEFORE: &str = "hooks/task.change.before";
    pub const HOOK_IMPORTED_MCP_ELICITATION: &str = "hooks/mcp.elicitation";
    pub const HOOK_IMPORTED_MCP_ELICITATION_RESULT: &str = "hooks/mcp.elicitation.result";
    pub const HOOK_IMPORTED_SKILL_SHELL_BEFORE: &str = "hooks/skill.shell.before";
    pub const HOOK_IMPORTED_MODEL_SWITCH_BEFORE: &str = "hooks/model.switch.before";
    pub const HOOK_IMPORTED_MODEL_SWITCH_AFTER: &str = "hooks/model.switch.after";
    pub const HOOK_IMPORTED_TURN_COMPLETED: &str = "hooks/imported.turn.completed";
    pub const HOOK_WORKTREE_CREATE: &str = "hooks/worktree.create";
    pub const HOOK_WORKTREE_REMOVE: &str = "hooks/worktree.remove";
    pub const HOOK_USER_PROMPT_SUBMIT: &str = "hooks/prompt.submit";
    pub const HOOK_USER_PROMPT_EXPANSION: &str = "hooks/prompt.expand";
    pub const HOOK_TOOL_FAILURE: &str = "hooks/tool.failure";
    pub const HOOK_TOOL_DEFINITION: &str = "hooks/tool.definition";
    pub const HOOK_AGENT_STOP: &str = "hooks/agent.stop";
    pub const HOOK_IMPORTED_CLAUDE_STOP: &str = "hooks/imported.claude.stop";
    pub const HOOK_AGENT_CANCEL: &str = "hooks/agent.cancel";
    pub const HOOK_COMMAND_AFTER: &str = "hooks/shell.after";
    pub const HOOK_CHAT_MESSAGES_TRANSFORM: &str = "hooks/chat.messages";
    pub const HOOK_PRE_RUN: &str = "hooks/run.pre";
    pub const HOOK_POST_RUN: &str = "hooks/run.post";
    pub const HOOK_MODEL_REQUEST_BEFORE: &str = "hooks/model.request.before";
    pub const HOOK_MODEL_REQUEST_AFTER: &str = "hooks/model.request.after";
    pub const HOOK_IMPORTED_MODEL_ATTEMPT_BEFORE: &str = "hooks/model.attempt.before";
    pub const HOOK_IMPORTED_MODEL_ATTEMPT_AFTER: &str = "hooks/model.attempt.after";
    pub const HOOK_MODEL_REQUEST_ERROR: &str = "hooks/model.request.error";
    pub const HOOK_COMPACTION_BEFORE: &str = "hooks/compaction.before";
    pub const HOOK_COMPACTION_AFTER: &str = "hooks/compaction.after";
    pub const HOOK_SUBAGENT_START: &str = "hooks/subagent.start";
    pub const HOOK_SUBAGENT_STOP: &str = "hooks/subagent.stop";
    pub const HOOK_PERMISSION_REQUEST: &str = "hooks/permission.request";

    // plugin -> host
    pub const HOST_LOG: &str = "host/log";
    pub const HOST_EVENT_PUBLISH: &str = "host/event.publish";
    pub const HOST_EVENT_SUBSCRIBE: &str = "host/event.subscribe";
    pub const HOST_EVENT_UNSUBSCRIBE: &str = "host/event.unsubscribe";
    pub const HOST_CONFIG_READ: &str = "host/config.read";
    pub const HOST_PERMISSION_CHECK_PATH: &str = "host/permission.check_path";
    pub const HOST_PERMISSION_CHECK_NETWORK: &str = "host/permission.check_network";
    pub const HOST_PERMISSION_CHECK_RESOLVED_NETWORK: &str =
        "host/permission.check_resolved_network";
    pub const HOST_PERMISSION_REQUIRE_PATH: &str = "host/permission.require_path";
    pub const HOST_PERMISSION_REQUIRE_NETWORK: &str = "host/permission.require_network";
    pub const HOST_CONFIG_RELOAD_REQUEST: &str = "host/config.reload.request";
    pub const HOST_CONFIG_RELOAD_STATUS: &str = "host/config.reload.status";
    pub const HOST_TOOL_INVOKE: &str = "host/tool.invoke";
    pub const HOST_SERVICE_INVOKE: &str = "host/service.invoke";
    pub const HOST_ASK_USER: &str = "host/ask_user";
    pub const HOST_AGENT_SPAWN: &str = "host/agent.spawn";
    pub const HOST_COMPANION_CONTEXT: &str = "host/companion.context";
    pub const HOST_COMPANION_OPERATION: &str = "host/companion.operation";
    pub const HOST_MANAGE_INTEGRATIONS: &str = "host/integrations.manage";
    pub const HOST_BOT_CONTEXT: &str = "host/bot.context";
    pub const HOST_BOT_OPERATION: &str = "host/bot.operation";
    pub const HOST_AGENT_MESSAGE: &str = "host/agent.message";
    pub const HOST_AGENT_WAIT: &str = "host/agent.wait";
    pub const HOST_AGENT_FOLLOWUP: &str = "host/agent.followup";
    pub const HOST_AGENT_CANCEL: &str = "host/agent.cancel";
    pub const HOST_TEAM_OPERATION: &str = "host/team.operation";
    pub const HOST_TOOL_LIST: &str = "host/tool.list";
    pub const HOST_CONTEXT_STATUS: &str = "host/context.status";
    pub const HOST_SESSION_STREAM: &str = "host/session.stream";
    /// One typed session operation (`Query` or `Command`).
    pub const HOST_SESSION_OP: &str = "host/session.op";
    pub const HOST_WORKSPACE_QUERY: &str = "host/workspace.query";
    pub const HOST_IMAGE_EXECUTE: &str = "host/image.execute";
    pub const HOST_COMMAND_REGISTRY_REGISTER: &str = "host/command.registry.register";
    pub const HOST_COMMAND_REGISTRY_UPDATE: &str = "host/command.registry.update";
    pub const HOST_COMMAND_REGISTRY_REMOVE: &str = "host/command.registry.remove";
    pub const HOST_COMMAND_REGISTRY_LIST: &str = "host/command.registry.list";
    pub const HOST_TOOL_REGISTRY_REGISTER: &str = "host/tool.registry.register";
    pub const HOST_TOOL_REGISTRY_UPDATE: &str = "host/tool.registry.update";
    pub const HOST_TOOL_REGISTRY_REMOVE: &str = "host/tool.registry.remove";
    pub const HOST_TOOL_REGISTRY_LIST: &str = "host/tool.registry.list";
    pub const HOST_STORAGE_GET: &str = "host/storage.get";
    pub const HOST_STORAGE_SET: &str = "host/storage.set";
    pub const HOST_STORAGE_DELETE: &str = "host/storage.delete";
    pub const HOST_STORAGE_LIST: &str = "host/storage.list";
    pub const HOST_SECRET_GET: &str = "host/secret.get";
    pub const HOST_SECRET_SET: &str = "host/secret.set";
    pub const HOST_SECRET_DELETE: &str = "host/secret.delete";
    pub const HOST_SECRET_LIST: &str = "host/secret.list";
    pub const HOST_PLUGIN_STATUS_LIST: &str = "host/plugin.status.list";
    pub const HOST_PLUGIN_STATUS_GET: &str = "host/plugin.status.get";
    /// Plugin discovery: every loaded plugin with its summary, tags and tools.
    pub const HOST_PLUGIN_LIST: &str = "host/plugin.list";
    pub const HOST_LSP_LIST_SERVERS: &str = "host/lsp.list_servers";
    pub const HOST_HOOK_LIST: &str = "host/hook.list";
    pub const HOST_UI_DISPLAY_CONTRIBUTE: &str = "host/ui.display.contribute";
    pub const HOST_UI_DISPLAY_REMOVE: &str = "host/ui.display.remove";
    pub const HOST_NOTIFY: &str = "host/notify";
    pub const HOST_UI_THEME_REGISTER: &str = "host/ui.theme.register";
    pub const HOST_UI_THEME_LIST: &str = "host/ui.theme.list";
    pub const HOST_UI_THEME_REMOVE: &str = "host/ui.theme.remove";
}
