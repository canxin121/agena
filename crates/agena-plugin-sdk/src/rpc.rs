//! JSON-RPC 2.0 envelopes shared between SDK and host. Method names live as
//! constants in [`method`] so both sides agree on a single source of truth.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::host_api::HostCallbackContext;

/// Current wire protocol version negotiated during `meta/init`.
pub const PROTOCOL_VERSION: u32 = 3;

#[derive(Debug, Clone, Serialize, Deserialize)]
/// A JSON-RPC request.
pub struct Request {
    /// Protocol version marker (`"2.0"`).
    pub jsonrpc: JsonRpcVersion,
    /// Request identifier echoed in the matching [`Response`].
    pub id: RequestId,
    /// RPC method name from [`method`].
    pub method: String,
    /// Optional JSON parameters payload.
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
    /// Protocol version marker (`"2.0"`).
    pub jsonrpc: JsonRpcVersion,
    /// Notification method name from [`method`].
    pub method: String,
    /// Optional JSON parameters payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub params: Option<Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// A JSON-RPC response.
pub struct Response {
    /// Protocol version marker (`"2.0"`).
    pub jsonrpc: JsonRpcVersion,
    /// Identifier of the [`Request`] being answered.
    pub id: RequestId,
    /// Either a `result` value or a structured [`ErrorObject`].
    #[serde(flatten)]
    pub payload: ResponsePayload,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(untagged)]
/// Payload of a JSON-RPC response.
pub enum ResponsePayload {
    /// Successful response carrying a JSON result.
    Ok { result: Value },
    /// Error response carrying a JSON-RPC [`ErrorObject`].
    Err { error: ErrorObject },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// A JSON-RPC error object.
pub struct ErrorObject {
    /// Numeric error code from [`codes`].
    pub code: i32,
    /// Safe-by-default human-readable error message.
    pub message: String,
    /// Optional structured diagnostic payload (e.g. serialized `PluginError`).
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
    /// Signed 64-bit numeric request ID.
    Num(i64),
    /// String request ID.
    Str(String),
}

/// Parameters payload for the [`method::CANCEL_REQUEST`] (`$/cancelRequest`) notification.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CancelRequest {
    /// Identifier of the in-flight request to cancel.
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
#[allow(clippy::large_enum_variant)]
pub enum Frame {
    /// An incoming request expecting a [`Response`].
    Request(Request),
    /// A response matching a prior [`Request`].
    Response(Response),
    /// A one-way notification expecting no response.
    Notification(Notification),
}

/// JSON-RPC error code ranges. Custom agena codes live in -33xxx.
pub mod codes {
    /// JSON-RPC / LSP error code indicating the request was cancelled by the caller.
    pub const REQUEST_CANCELLED: i32 = -32800;
    /// Standard JSON-RPC 2.0 parse error code.
    pub const PARSE_ERROR: i32 = -32700;
    /// Standard JSON-RPC 2.0 invalid request error code.
    pub const INVALID_REQUEST: i32 = -32600;
    /// Standard JSON-RPC 2.0 method-not-found error code.
    pub const METHOD_NOT_FOUND: i32 = -32601;
    /// Standard JSON-RPC 2.0 invalid parameters error code.
    pub const INVALID_PARAMS: i32 = -32602;
    /// Standard JSON-RPC 2.0 internal error code.
    pub const INTERNAL_ERROR: i32 = -32603;

    /// Agena custom error code for generic plugin failures.
    pub const PLUGIN_GENERIC: i32 = -33001;
    /// Agena custom error code when a plugin call times out.
    pub const PLUGIN_TIMEOUT: i32 = -33002;
    /// Agena custom error code when a plugin does not implement a requested method or hook.
    pub const PLUGIN_NOT_IMPLEMENTED: i32 = -33003;
    /// Agena custom error code for plugin-level parameter validation failures.
    pub const PLUGIN_INVALID_PARAMS: i32 = -33004;
    /// Agena custom error code when a plugin transport disconnects unexpectedly.
    pub const PLUGIN_DISCONNECTED: i32 = -33005;
    /// Agena custom error code when a plugin panics during execution.
    pub const PLUGIN_PANICKED: i32 = -33006;
    /// Agena custom error code when the host callback endpoint is unavailable.
    pub const HOST_UNAVAILABLE: i32 = -33007;
    /// Agena custom error code when a request is denied by runtime policy.
    pub const POLICY_DENIED: i32 = -33009;
    /// Agena custom error code when the user declines an interactive approval or prompt.
    pub const USER_DECLINED: i32 = -33010;
    /// Agena custom error code when a required host capability is unavailable.
    pub const CAPABILITY_UNAVAILABLE: i32 = -33011;
    /// Agena custom error code when a requested tool is unavailable.
    pub const TOOL_UNAVAILABLE: i32 = -33012;
}

/// Method-name constants. **Both sides** import from here.
pub mod method {
    /// Notification method requesting cancellation of an in-flight RPC call.
    pub const CANCEL_REQUEST: &str = "$/cancelRequest";
    // host -> plugin
    /// Host-to-plugin initialization handshake method.
    pub const META_INIT: &str = "meta/init";
    /// Host-to-plugin notification signaling that startup completed.
    pub const META_READY: &str = "meta/ready";
    /// Host-to-plugin graceful shutdown request method.
    pub const META_SHUTDOWN: &str = "meta/shutdown";
    /// Host-to-plugin method requesting the plugin's manifest.
    pub const META_MANIFEST: &str = "meta/manifest";
    /// Host-to-plugin liveness check method.
    pub const META_PING: &str = "meta/ping";
    /// HTTP-only atomic update of a retained plugin's callback destination.
    pub const META_HOST_REBIND: &str = "meta/host.rebind";
    /// HTTP-only retained-instance callback generation registration.
    pub const META_HOST_FORK: &str = "meta/host.fork";
    /// HTTP-only retirement of one registered callback generation.
    pub const META_HOST_RETIRE: &str = "meta/host.retire";
    /// Host-to-plugin method querying HTTP transport instance state.
    pub const META_HTTP_STATE: &str = "meta/http.state";

    /// Hook method invoked before a tool executes.
    pub const HOOK_TOOL_BEFORE: &str = "hooks/tool.before";
    /// Hook method invoked after a tool completes.
    pub const HOOK_TOOL_AFTER: &str = "hooks/tool.after";
    /// Hook method invoked to customize tool result rendering.
    pub const HOOK_TOOL_RENDER: &str = "hooks/tool.render";
    /// Host-to-plugin method invoking a plugin-provided tool synchronously.
    pub const HOOK_TOOL_INVOKE: &str = "hooks/tool.invoke";
    /// Host-to-plugin method invoking a plugin-provided streaming tool.
    pub const HOOK_TOOL_INVOKE_STREAM: &str = "hooks/tool.invoke.stream";
    /// Host-to-plugin method invoking a plugin-provided slash command.
    pub const COMMAND_INVOKE: &str = "command/invoke";
    /// Host-to-plugin method invoking a plugin-exported service endpoint.
    pub const SERVICE_INVOKE: &str = "service/invoke";
    /// Notification: plugin → host, one chunk in an open stream.
    pub const TOOL_STREAM_CHUNK: &str = "tool.stream.chunk";
    /// Notification: plugin → host, terminal frame in a stream.
    pub const TOOL_STREAM_END: &str = "tool.stream.end";
    /// Notification: plugin → host, stream finished with an error.
    pub const TOOL_STREAM_ERROR: &str = "tool.stream.error";
    /// Hook method invoked when a chat message is processed.
    pub const HOOK_CHAT_MESSAGE: &str = "hooks/chat.message";
    /// Hook method invoked to inspect or modify chat request parameters.
    pub const HOOK_CHAT_PARAMS: &str = "hooks/chat.params";
    /// Hook method invoked to inspect or modify chat HTTP headers.
    pub const HOOK_CHAT_HEADERS: &str = "hooks/chat.headers";
    /// Hook method invoked to transform the chat system prompt.
    pub const HOOK_CHAT_SYSTEM_TRANSFORM: &str = "hooks/chat.system";
    /// Hook method invoked to list or augment model providers.
    pub const HOOK_PROVIDER_LIST: &str = "hooks/provider.list";
    /// Hook method invoked when a user-facing notification is emitted.
    pub const HOOK_NOTIFICATION: &str = "hooks/notification";
    /// Hook method invoked before a shell command executes.
    pub const HOOK_COMMAND_BEFORE: &str = "hooks/shell.before";
    /// Hook method invoked to customize shell command environment variables.
    pub const HOOK_SHELL_ENV: &str = "hooks/shell.env";
    /// Hook method invoked when resolved configuration is delivered to the plugin.
    pub const HOOK_CONFIG: &str = "hooks/config.resolved";
    /// Hook method invoked when a session starts.
    pub const HOOK_SESSION_START: &str = "hooks/session.start";
    /// Hook method invoked when a session ends.
    pub const HOOK_SESSION_END: &str = "hooks/session.end";
    /// Hook method invoked when the user submits a prompt.
    pub const HOOK_USER_PROMPT_SUBMIT: &str = "hooks/prompt.submit";
    /// Hook method invoked when a tool invocation fails.
    pub const HOOK_TOOL_FAILURE: &str = "hooks/tool.failure";
    /// Hook method invoked to inspect or transform tool definitions.
    pub const HOOK_TOOL_DEFINITION: &str = "hooks/tool.definition";
    /// Hook method invoked when an agent run stops.
    pub const HOOK_AGENT_STOP: &str = "hooks/agent.stop";
    /// Hook method invoked when an agent run is cancelled.
    pub const HOOK_AGENT_CANCEL: &str = "hooks/agent.cancel";
    /// Hook method invoked after a shell command finishes.
    pub const HOOK_COMMAND_AFTER: &str = "hooks/shell.after";
    /// Hook method invoked to transform outbound chat messages.
    pub const HOOK_CHAT_MESSAGES_TRANSFORM: &str = "hooks/chat.messages";
    /// Hook method invoked before an agent turn run starts.
    pub const HOOK_PRE_RUN: &str = "hooks/run.pre";
    /// Hook method invoked after an agent turn run finishes.
    pub const HOOK_POST_RUN: &str = "hooks/run.post";
    /// Hook method invoked before a model API request is sent.
    pub const HOOK_MODEL_REQUEST_BEFORE: &str = "hooks/model.request.before";
    /// Hook method invoked after a model API response is received.
    pub const HOOK_MODEL_REQUEST_AFTER: &str = "hooks/model.request.after";
    /// Hook method invoked when a model API request fails.
    pub const HOOK_MODEL_REQUEST_ERROR: &str = "hooks/model.request.error";
    /// Hook method invoked before conversation context compaction runs.
    pub const HOOK_COMPACTION_BEFORE: &str = "hooks/compaction.before";
    /// Hook method invoked after conversation context compaction completes.
    pub const HOOK_COMPACTION_AFTER: &str = "hooks/compaction.after";
    /// Hook method invoked when a sub-agent starts.
    pub const HOOK_SUBAGENT_START: &str = "hooks/subagent.start";
    /// Hook method invoked when a sub-agent stops.
    pub const HOOK_SUBAGENT_STOP: &str = "hooks/subagent.stop";
    /// Hook method invoked when a permission check requires plugin handling.
    pub const HOOK_PERMISSION_REQUEST: &str = "hooks/permission.request";

    // plugin -> host
    /// Plugin-to-host method for emitting structured log records.
    pub const HOST_LOG: &str = "host/log";
    /// Plugin-to-host method for publishing an event on the host event bus.
    pub const HOST_EVENT_PUBLISH: &str = "host/event.publish";
    /// Plugin-to-host method for subscribing to host event bus topics.
    pub const HOST_EVENT_SUBSCRIBE: &str = "host/event.subscribe";
    /// Plugin-to-host method for unsubscribing from host event bus topics.
    pub const HOST_EVENT_UNSUBSCRIBE: &str = "host/event.unsubscribe";
    /// Plugin-to-host method for reading resolved host configuration values.
    pub const HOST_CONFIG_READ: &str = "host/config.read";
    /// Plugin-to-host method for checking filesystem path permissions without prompting.
    pub const HOST_PERMISSION_CHECK_PATH: &str = "host/permission.check_path";
    /// Plugin-to-host method for checking network target permissions without prompting.
    pub const HOST_PERMISSION_CHECK_NETWORK: &str = "host/permission.check_network";
    /// Plugin-to-host method for checking permissions on a resolved network address.
    pub const HOST_PERMISSION_CHECK_RESOLVED_NETWORK: &str =
        "host/permission.check_resolved_network";
    /// Plugin-to-host method for requiring filesystem path permission, prompting if needed.
    pub const HOST_PERMISSION_REQUIRE_PATH: &str = "host/permission.require_path";
    /// Plugin-to-host method for requiring network permission, prompting if needed.
    pub const HOST_PERMISSION_REQUIRE_NETWORK: &str = "host/permission.require_network";
    /// Plugin-to-host method for requesting a configuration reload.
    pub const HOST_CONFIG_RELOAD_REQUEST: &str = "host/config.reload.request";
    /// Plugin-to-host method for querying configuration reload status.
    pub const HOST_CONFIG_RELOAD_STATUS: &str = "host/config.reload.status";
    /// Plugin-to-host method for invoking another registered tool.
    pub const HOST_TOOL_INVOKE: &str = "host/tool.invoke";
    /// Plugin-to-host method for invoking another plugin's exported service method.
    pub const HOST_SERVICE_INVOKE: &str = "host/service.invoke";
    /// Plugin-to-host method for prompting the user with an interactive question.
    pub const HOST_ASK_USER: &str = "host/ask_user";
    /// Plugin-to-host method for spawning a sub-agent.
    pub const HOST_AGENT_SPAWN: &str = "host/agent.spawn";
    /// Plugin-to-host method for reading companion policy and runtime context.
    pub const HOST_COMPANION_CONTEXT: &str = "host/companion.context";
    /// Plugin-to-host method for executing a companion operation.
    pub const HOST_COMPANION_OPERATION: &str = "host/companion.operation";
    /// Plugin-to-host method for managing external channel integrations.
    pub const HOST_MANAGE_INTEGRATIONS: &str = "host/integrations.manage";
    /// Plugin-to-host method for reading Bot profile and runtime context.
    pub const HOST_BOT_CONTEXT: &str = "host/bot.context";
    /// Plugin-to-host method for executing a Bot management operation.
    pub const HOST_BOT_OPERATION: &str = "host/bot.operation";
    /// Plugin-to-host method for sending a message to a running sub-agent.
    pub const HOST_AGENT_MESSAGE: &str = "host/agent.message";
    /// Plugin-to-host method for waiting on sub-agent completion or updates.
    pub const HOST_AGENT_WAIT: &str = "host/agent.wait";
    /// Plugin-to-host method for sending a follow-up prompt to a sub-agent.
    pub const HOST_AGENT_FOLLOWUP: &str = "host/agent.followup";
    /// Plugin-to-host method for cancelling a running sub-agent.
    pub const HOST_AGENT_CANCEL: &str = "host/agent.cancel";
    /// Plugin-to-host method for executing a multi-agent team operation.
    pub const HOST_TEAM_OPERATION: &str = "host/team.operation";
    /// Plugin-to-host method for listing available tools.
    pub const HOST_TOOL_LIST: &str = "host/tool.list";
    /// Plugin-to-host method for querying active context window status.
    pub const HOST_CONTEXT_STATUS: &str = "host/context.status";
    /// Plugin-to-host method for reading or subscribing to a session stream.
    pub const HOST_SESSION_STREAM: &str = "host/session.stream";
    /// One typed session operation (`Query` or `Command`).
    pub const HOST_SESSION_OP: &str = "host/session.op";
    /// Plugin-to-host method for querying workspace metadata and state.
    pub const HOST_WORKSPACE_QUERY: &str = "host/workspace.query";
    /// Plugin-to-host method for executing an image generation or editing request.
    pub const HOST_IMAGE_EXECUTE: &str = "host/image.execute";
    /// Plugin-to-host method for dynamically registering a slash command.
    pub const HOST_COMMAND_REGISTRY_REGISTER: &str = "host/command.registry.register";
    /// Plugin-to-host method for updating a dynamically registered slash command.
    pub const HOST_COMMAND_REGISTRY_UPDATE: &str = "host/command.registry.update";
    /// Plugin-to-host method for removing a dynamically registered slash command.
    pub const HOST_COMMAND_REGISTRY_REMOVE: &str = "host/command.registry.remove";
    /// Plugin-to-host method for listing dynamically registered slash commands.
    pub const HOST_COMMAND_REGISTRY_LIST: &str = "host/command.registry.list";
    /// Plugin-to-host method for dynamically registering a tool.
    pub const HOST_TOOL_REGISTRY_REGISTER: &str = "host/tool.registry.register";
    /// Plugin-to-host method for updating a dynamically registered tool.
    pub const HOST_TOOL_REGISTRY_UPDATE: &str = "host/tool.registry.update";
    /// Plugin-to-host method for removing a dynamically registered tool.
    pub const HOST_TOOL_REGISTRY_REMOVE: &str = "host/tool.registry.remove";
    /// Plugin-to-host method for listing dynamically registered tools.
    pub const HOST_TOOL_REGISTRY_LIST: &str = "host/tool.registry.list";
    /// Plugin-to-host method for reading a key from plugin key-value storage.
    pub const HOST_STORAGE_GET: &str = "host/storage.get";
    /// Plugin-to-host method for writing a key in plugin key-value storage.
    pub const HOST_STORAGE_SET: &str = "host/storage.set";
    /// Plugin-to-host method for deleting a key from plugin key-value storage.
    pub const HOST_STORAGE_DELETE: &str = "host/storage.delete";
    /// Plugin-to-host method for listing keys in plugin key-value storage.
    pub const HOST_STORAGE_LIST: &str = "host/storage.list";
    /// Plugin-to-host method for reading a secret from plugin secret storage.
    pub const HOST_SECRET_GET: &str = "host/secret.get";
    /// Plugin-to-host method for storing a secret in plugin secret storage.
    pub const HOST_SECRET_SET: &str = "host/secret.set";
    /// Plugin-to-host method for deleting a secret from plugin secret storage.
    pub const HOST_SECRET_DELETE: &str = "host/secret.delete";
    /// Plugin-to-host method for listing secret keys in plugin secret storage.
    pub const HOST_SECRET_LIST: &str = "host/secret.list";
    /// Plugin-to-host method for listing runtime statuses of all loaded plugins.
    pub const HOST_PLUGIN_STATUS_LIST: &str = "host/plugin.status.list";
    /// Plugin-to-host method for querying the runtime status of a single plugin.
    pub const HOST_PLUGIN_STATUS_GET: &str = "host/plugin.status.get";
    /// Plugin discovery: every loaded plugin with its summary, tags and tools.
    pub const HOST_PLUGIN_LIST: &str = "host/plugin.list";
    /// Plugin-to-host method for listing configured language servers.
    pub const HOST_LSP_LIST_SERVERS: &str = "host/lsp.list_servers";
    /// Plugin-to-host method for listing registered hooks across plugins.
    pub const HOST_HOOK_LIST: &str = "host/hook.list";
    /// Plugin-to-host method for contributing a UI display item.
    pub const HOST_UI_DISPLAY_CONTRIBUTE: &str = "host/ui.display.contribute";
    /// Plugin-to-host method for removing a previously contributed UI display item.
    pub const HOST_UI_DISPLAY_REMOVE: &str = "host/ui.display.remove";
    /// Plugin-to-host method for emitting a user-facing notification.
    pub const HOST_NOTIFY: &str = "host/notify";
    /// Plugin-to-host method for registering a custom UI theme.
    pub const HOST_UI_THEME_REGISTER: &str = "host/ui.theme.register";
    /// Plugin-to-host method for listing registered UI themes.
    pub const HOST_UI_THEME_LIST: &str = "host/ui.theme.list";
    /// Plugin-to-host method for removing a registered UI theme.
    pub const HOST_UI_THEME_REMOVE: &str = "host/ui.theme.remove";
}
