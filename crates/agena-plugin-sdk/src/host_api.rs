//! `HostClient` — the API plugins use to call back into the host.
//!
//! At runtime the host injects a concrete impl into `Plugin::init`. For tests
//! and minimal plugins, [`NoopHostClient`] returns errors for everything.

use std::collections::BTreeMap;
use std::future::Future;
use std::sync::Arc;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};

use crate::attachment::AttachmentItem;
use crate::browser::BrowserController;
use crate::error::{PluginError, Result};
use crate::hooks::{EventEnvelope, EventFilter, ToolInvokeOutput};
use crate::identity::{PluginKey, ToolKey};
use crate::manifest::{
    CommandDefinition, PathKind, PluginDisplayContribution, PluginTerminalThemeColors,
    ToolDefinition,
};
pub use agena_domain::{BackgroundActivity, BackgroundActivityKind};
mod bot;
mod companion;
mod integrations;
mod mcp_apps;
mod operations;
pub use operations::HostClientExt;
mod session;
mod workspace;
pub use bot::{BotAction, BotProfileRequest, BotRequest};
pub use companion::{CompanionAction, CompanionRequest};
pub use integrations::{IntegrationAction, IntegrationRequest};
pub use mcp_apps::{
    McpAppCatalogSnapshot, McpAppCatalogWatch, McpAppCatalogWatches, McpAppHostBinding,
    McpAppHostRequest, McpAppLegacyTaskView, McpAppServerTaskPort, mcp_app_request_binding,
    mcp_app_resource_catalog_wait, mcp_app_server_task, scope_mcp_app_request,
};
pub use session::{
    HostExecutionList, HostExecutionSummary, HostPartsPage, HostQueuedMessage, HostSessionAgent,
    HostSessionModel, HostSessionReadDirection, HostSessionReadRequest, HostSessionSearchRequest,
    HostSessionState, HostSessionStreamKind, HostSessionStreamRequest, SessionOp,
    SessionOpResponse,
};
pub use workspace::{HostWorkspaceQuery, HostWorkspaceQueryRequest, HostWorkspaceQueryResponse};

/// Resources reported by a native, host-managed child process.
/// With MXC enabled, the host compiles configured permissions directly. These
/// declarations are fallback checks when MXC is off and resource_guard is on;
/// they never grant authority beyond the current host scope.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct HostProcessResources {
    pub cwd: Option<String>,
    pub reads: Vec<String>,
    pub writes: Vec<String>,
    /// Optional fallback outbound targets, checked only for direct execution
    /// with resource_guard enabled. MXC uses the full configured native network
    /// policy, including every independent ceiling and persisted denial.
    pub network: Vec<String>,
}

/// A native host result. Remote plugin RPC never accepts or returns this as
/// an authorization capability; only the host constructs the policy value.
#[derive(Debug, Clone)]
pub struct HostPreparedProcessSandbox {
    pub scope: String,
    pub workspace_root: String,
    pub cwd: String,
    pub additional_working_directories: Vec<std::path::PathBuf>,
    pub policy: serde_json::Value,
    /// Current authority for trusted native workers that validate individual
    /// resources inside the kernel boundary. Never exposed through plugin RPC.
    pub permission_snapshot: Option<serde_json::Value>,
    /// A one-call approval or operator scope must end with its originating call.
    pub call_bound: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// MCP server specification for permission checks.
pub enum HostMcpServerSpec {
    Stdio {
        command: String,
        #[serde(default)]
        args: Vec<String>,
        #[serde(default)]
        env: BTreeMap<String, String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
    },
    Http {
        url: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bearer: Option<String>,
        #[serde(default)]
        headers: BTreeMap<String, String>,
    },
}

/// Reserved `HostCallbackContext::call_id` for a session-scoped callback.
///
/// A session hook (`session.start`, `chat.*`, `run.pre`, …) belongs to a
/// session but not to any transcript tool call. Host APIs that normally need a
/// live tool authority accept this value and authorize under the session's
/// policy instead. It never names a real `ToolId`, which is nonnegative.
pub const SESSION_SCOPED_CALL_ID: i64 = -1;

#[async_trait]
/// Client interface used by plugins to call host capabilities.
pub trait HostClient: Send + Sync + 'static {
    /// Reads the current operator Bot context snapshot.
    async fn bot_context(&self) -> Result<serde_json::Value> {
        Err(unavailable())
    }
    /// Executes an operator Bot action against registered projects or sessions.
    async fn bot_operation(&self, _request: BotRequest) -> Result<serde_json::Value> {
        Err(unavailable())
    }
    /// Inspect or edit the current Bot from a native tool callback.
    async fn bot_profile_operation(
        &self,
        _request: BotProfileRequest,
    ) -> Result<serde_json::Value> {
        Err(unavailable())
    }

    /// Lists, inspects, proposes, or pauses assistant integration bindings.
    async fn manage_integrations(&self, _request: IntegrationRequest) -> Result<serde_json::Value> {
        Err(unavailable())
    }

    /// Reads the current assistant companion context snapshot.
    async fn companion_context(&self) -> Result<serde_json::Value> {
        Err(unavailable())
    }
    /// Executes an assistant companion profile or reminder operation.
    async fn companion_operation(&self, _request: CompanionRequest) -> Result<serde_json::Value> {
        Err(unavailable())
    }

    /// Emits a structured log record to the host logger.
    async fn log(&self, level: LogLevel, message: String, fields: serde_json::Value);

    /// Publishes an event onto the host event bus.
    async fn publish_event(&self, env: EventEnvelope) -> Result<()>;

    /// Publish a lifecycle observation for notification history.
    async fn publish_activity(&self, activity: BackgroundActivity) -> Result<()> {
        let _ = activity;
        Err(unavailable())
    }

    /// Bind operator controls to the browser plugin instance that owns the calling session.
    async fn register_browser_controller(
        &self,
        _controller: Arc<dyn BrowserController>,
    ) -> Result<()> {
        Err(unavailable())
    }

    /// Subscribes to host event bus envelopes matching `filter`.
    async fn subscribe_events(&self, filter: EventFilter) -> Result<EventSubscription>;

    /// Cancels a previously created event or session-stream subscription.
    async fn unsubscribe_events(&self, subscription_id: String) -> Result<()> {
        let _ = subscription_id;
        Err(unavailable())
    }

    /// Reads resolved host configuration, optionally narrowed to a dotted `path`.
    async fn read_config(&self, path: Option<String>) -> Result<serde_json::Value>;

    /// Authorize the native MCP management plugin's read of the configured
    /// global settings file for its connection catalog.
    async fn require_mcp_global_config_read(&self) -> Result<()> {
        Err(unavailable())
    }

    // ---------------- permission queries ----------------
    //
    // These are read-only policy lookups. They answer what the effective
    // permission configuration says about a target; they do not gate anything
    // and they do not change policy state. A plugin that performs its own I/O
    // must call `require_*_permission` before touching user paths or network targets, and
    // to honour the answer — but the host cannot enforce that for a plugin
    // that runs its own process or syscalls.

    /// Ask what the effective policy says about one path access.
    async fn check_path_permission(
        &self,
        _request: PathPermissionQuery,
    ) -> Result<PermissionQuery> {
        Err(unavailable())
    }

    /// Ask what the effective policy says about one outbound network target.
    async fn check_network_permission(&self, _target: String) -> Result<PermissionQuery> {
        Err(unavailable())
    }

    /// Root catalog for a native MCP bridge callback in a live project session.
    async fn mcp_session_roots(&self) -> Result<Option<Vec<std::path::PathBuf>>> {
        Ok(None)
    }

    /// Check one numeric DNS result against the already-approved hostname and
    /// port, including IP/CIDR rules and inherited authority ceilings.
    /// Call `require_network_permission` first and pin the permitted addresses
    /// in the actual transport; this query does not grant hostname approval.
    async fn check_resolved_network_permission(
        &self,
        _original: String,
        _resolved: String,
    ) -> Result<PermissionQuery> {
        Err(PluginError::from_kind(
            crate::PluginErrorKind::HostUnavailable,
            "the host cannot validate resolved network addresses",
        ))
    }

    /// Authorize an access before performing I/O. Runtime hosts resolve remembered
    /// rules, automatically review `auto`, and wait for approval for `ask`.
    /// The default supports explicit allow/deny only; hosts without an approval
    /// implementation fail closed with `HostUnavailable` for `Ask`.
    async fn require_path_permission(&self, request: PathPermissionQuery) -> Result<()> {
        match self.check_path_permission(request.clone()).await? {
            PermissionQuery::Allow {} => Ok(()),
            PermissionQuery::Deny { reason } => Err(policy_denied_path(&request, &reason)),
            PermissionQuery::Ask { .. } => Err(unavailable()),
        }
    }

    /// Authorize an outbound connection through the same approval flow as host
    /// tools. Unlike `check_network_permission`, this may wait for the user.
    async fn require_network_permission(&self, target: String) -> Result<()> {
        match self.check_network_permission(target.clone()).await? {
            PermissionQuery::Allow {} => Ok(()),
            PermissionQuery::Deny { reason } => Err(policy_denied_network(&target, &reason)),
            PermissionQuery::Ask { .. } => Err(unavailable()),
        }
    }

    /// Authorize an HTTP(S) URL for a transport that checks and pins its resolved addresses.
    /// A native host may share fresh DNS answers with that transport. Embedders can use
    /// the ordinary network check when the transport resolves separately.
    async fn require_pinned_http_permission(&self, target: String) -> Result<()> {
        self.require_network_permission(target).await
    }

    /// Queue a reload after the originating plugin call (including its nested
    /// calls or stream) finishes. Return acceptance, never a completed report.
    /// Do not wait for completion inside the originating call: it is a barrier.
    /// An accepted task survives cancellation of that call; runtime shutdown
    /// cancels pending work. Separate originating calls may queue separate tasks.
    async fn request_config_reload(&self) -> Result<HostConfigReloadRequestResponse> {
        Err(unavailable())
    }

    /// Query a previously accepted reload task. Task history is bounded; an
    /// unknown/expired ID is reported as an error, never inferred as success.
    async fn config_reload_status(
        &self,
        _request: HostConfigReloadStatusRequest,
    ) -> Result<HostConfigReloadStatusResponse> {
        Err(unavailable())
    }

    /// Invokes another tool registered in the host by canonical or model-visible name.
    async fn invoke_tool(&self, tool: String, input: serde_json::Value)
    -> Result<ToolInvokeOutput>;

    /// Invoke one explicitly imported service. The host resolves the provider
    /// from the immutable manifest graph; callers cannot select or discover a
    /// provider at invocation time.
    async fn invoke_service(
        &self,
        _req: crate::PluginServiceInvokeInput,
    ) -> Result<crate::PluginServiceInvokeOutput> {
        Err(unavailable())
    }

    // ---------------- Host workflow capabilities ----------------
    //
    // These are optional host APIs any plugin may call; hosts that do not
    // implement one return `HostUnavailable`.

    /// Prompt the user for input via the active session UI (used by the
    /// `ask_user` tool).
    async fn ask_user(&self, _req: AskUserRequest) -> Result<AskUserResponse> {
        Err(unavailable())
    }

    /// Create an attached agent and return after its launch is durable.
    async fn spawn_agent(&self, _req: AgentSpawnRequest) -> Result<AgentHandle> {
        Err(unavailable())
    }

    /// Queue a message without starting an idle recipient.
    async fn message_agent(&self, _req: AgentMessageRequest) -> Result<AgentMessageReceipt> {
        Err(unavailable())
    }

    /// Wait for this callback session's mailbox, new input, or a timeout.
    async fn wait_agent(&self, _req: AgentWaitRequest) -> Result<AgentWaitResponse> {
        Err(unavailable())
    }

    /// Deliver more work to a child, starting an execution when it is idle.
    async fn followup_agent(&self, _req: AgentMessageRequest) -> Result<AgentHandle> {
        Err(unavailable())
    }

    /// Cancel a direct child's execution without deleting its session.
    async fn cancel_agent(&self, _req: AgentTargetRequest) -> Result<AgentMessageReceipt> {
        Err(unavailable())
    }

    /// Execute a built-in Agent Teams runtime operation for the active session tree.
    async fn team_operation(&self, _req: AgentTeamOperation) -> Result<serde_json::Value> {
        Err(unavailable())
    }

    /// List all currently registered tools (used by `tool_search`).
    async fn list_tools(&self) -> Result<Vec<ToolDescriptor>> {
        Err(unavailable())
    }

    /// Read the current session metadata.
    async fn get_session(&self, _req: HostGetSessionRequest) -> Result<HostGetSessionResponse> {
        Err(unavailable())
    }

    /// Search plain-text history in the calling session's authorized scope.
    async fn search_session_transcript(
        &self,
        _req: HostSessionSearchRequest,
    ) -> Result<serde_json::Value> {
        Err(unavailable())
    }

    /// Read bounded transcript entries relative to a retained entry ID.
    async fn read_session_transcript(
        &self,
        _req: HostSessionReadRequest,
    ) -> Result<serde_json::Value> {
        Err(unavailable())
    }

    /// Read safe context-window and compaction status for a session.
    async fn get_context_status(
        &self,
        _req: HostContextStatusRequest,
    ) -> Result<HostContextStatusResponse> {
        Err(unavailable())
    }

    /// Rename the current session.
    async fn rename_session(
        &self,
        _req: HostRenameSessionRequest,
    ) -> Result<HostRenameSessionResponse> {
        Err(unavailable())
    }

    /// Run one session operation.
    ///
    /// `SessionOp` wraps the same `Query`/`Command` enums every other transport
    /// uses, so a plugin can reach exactly what the Web and terminal clients
    /// reach. A new operation is added to those enums once; the host's
    /// exhaustive match then fails to compile until it is routed.
    async fn session_op(&self, _op: SessionOp) -> Result<SessionOpResponse> {
        Err(unavailable())
    }

    /// Execute any shared application query and retain its result envelope.
    async fn query(&self, query: agena_session_api::queries::Query) -> Result<serde_json::Value> {
        operations::response_value(self.session_op(SessionOp::Query(query)).await?, false)
    }

    /// Execute any shared application command and retain its result envelope.
    async fn command(
        &self,
        command: agena_session_api::commands::Command,
    ) -> Result<serde_json::Value> {
        operations::response_value(self.session_op(SessionOp::Command(command)).await?, true)
    }

    /// Subscribe to a live session stream. Returns a subscription id; events are
    /// delivered through the existing `subscribe_events` channel as
    /// `EventEnvelope` values whose payload decodes to `SessionChangeResource`.
    async fn session_stream(&self, _req: HostSessionStreamRequest) -> Result<EventSubscription> {
        Err(unavailable())
    }

    /// Read projects and their files, subject to the host's path permission
    /// fence. `Read` never returns more than the host's bounded read budget.
    async fn workspace_query(
        &self,
        _req: HostWorkspaceQueryRequest,
    ) -> Result<HostWorkspaceQueryResponse> {
        Err(unavailable())
    }

    /// Resolve an ephemeral connection for the bundled ChatGPT, Claude and
    /// Gemini tools against the active session's provider. This native-only
    /// callback is deliberately not exposed over plugin RPC: its result can
    /// contain credentials and must never become tool output or persisted settings.
    async fn builtin_provider_connection(&self) -> Result<BuiltinProviderConnection> {
        Err(unavailable())
    }

    /// Discover all enabled adapters of the active provider, retaining model
    /// provenance and partial failures. Native bundled provider plugin only;
    /// the returned catalog never contains credentials.
    async fn builtin_provider_models(&self) -> Result<serde_json::Value> {
        Err(unavailable())
    }

    /// Execute a terminal image generate/edit request against the current
    /// session's selected provider/model route. The host validates inputs and
    /// persists provider output before returning any attachment.
    async fn image_execute(
        &self,
        _req: HostImageExecuteRequest,
    ) -> Result<HostImageExecuteResponse> {
        Err(unavailable())
    }

    /// Dynamic command registry — register a new user-facing command owned by
    /// this plugin. Commands are the only user-facing surface of their kind:
    /// both clients read them from the server catalog.
    async fn register_command(
        &self,
        _req: HostCommandRegisterRequest,
    ) -> Result<HostCommandMutationResponse> {
        Err(unavailable())
    }

    /// Dynamic command registry — replace the definition of an existing command
    /// owned by this plugin (matched by `command.id`).
    async fn update_command(
        &self,
        _req: HostCommandUpdateRequest,
    ) -> Result<HostCommandMutationResponse> {
        Err(unavailable())
    }

    /// Dynamic command registry — remove a command owned by this plugin.
    async fn remove_command(
        &self,
        _req: HostCommandRemoveRequest,
    ) -> Result<HostCommandMutationResponse> {
        Err(unavailable())
    }

    /// Dynamic command registry — list the commands visible to the caller.
    async fn list_registered_commands(&self) -> Result<HostRegisteredCommandListResponse> {
        Err(unavailable())
    }

    /// LSP observability — list configured language servers.
    ///
    /// Kept as a host API because `agena.lsp.servers` is a plugin-implemented
    /// tool: its handler reads this projection directly.
    async fn lsp_list_servers(&self) -> Result<HostLspListServersResponse> {
        Err(unavailable())
    }

    /// Dynamic tool registry — register a new tool owned by this plugin.
    async fn register_tool(
        &self,
        _req: HostToolRegisterRequest,
    ) -> Result<HostToolMutationResponse> {
        Err(unavailable())
    }

    /// Dynamic tool registry — replace the definition of an existing tool owned by
    /// this plugin (matched by `tool.name`).
    async fn update_tool(&self, _req: HostToolUpdateRequest) -> Result<HostToolMutationResponse> {
        Err(unavailable())
    }

    /// Dynamic tool registry — remove a tool owned by this plugin.
    async fn remove_tool(&self, _req: HostToolRemoveRequest) -> Result<HostToolMutationResponse> {
        Err(unavailable())
    }

    /// Dynamic tool registry — list all registered tools known to the plugin host.
    async fn list_registered_tools(&self) -> Result<HostRegisteredToolListResponse> {
        Err(unavailable())
    }

    /// List every plugin loaded by the host, with manifest metadata (id,
    /// version, summary, tags) so plugins can discover each other without
    /// static host-capability gating.
    async fn list_plugins(&self) -> Result<HostPluginListResponse> {
        Err(unavailable())
    }

    /// Plugin-namespaced KV storage — read.
    async fn storage_get(&self, _req: HostStorageGetRequest) -> Result<HostStorageGetResponse> {
        Err(unavailable())
    }

    /// Plugin-namespaced KV storage — write.
    async fn storage_set(&self, _req: HostStorageSetRequest) -> Result<()> {
        Err(unavailable())
    }

    /// Plugin-namespaced KV storage — delete.
    async fn storage_delete(&self, _req: HostStorageDeleteRequest) -> Result<()> {
        Err(unavailable())
    }

    /// Plugin-namespaced KV storage — enumerate keys.
    async fn storage_list(&self, _req: HostStorageListRequest) -> Result<HostStorageListResponse> {
        Err(unavailable())
    }

    /// Plugin-scoped secret storage — read a secret value.
    async fn secret_get(&self, _req: HostSecretGetRequest) -> Result<HostSecretGetResponse> {
        Err(unavailable())
    }

    /// Plugin-scoped secret storage — write a secret value.
    async fn secret_set(&self, _req: HostSecretSetRequest) -> Result<()> {
        Err(unavailable())
    }

    /// Plugin-scoped secret storage — delete a secret value.
    async fn secret_delete(&self, _req: HostSecretDeleteRequest) -> Result<()> {
        Err(unavailable())
    }

    /// Plugin-scoped secret storage — list secret names (never values).
    async fn secret_list(&self) -> Result<HostSecretListResponse> {
        Err(unavailable())
    }

    /// Daemon lifecycle — list every plugin status known to the host.
    async fn plugin_status_list(&self) -> Result<HostPluginStatusListResponse> {
        Err(unavailable())
    }

    /// Daemon lifecycle — fetch a single plugin status by id.
    async fn plugin_status_get(
        &self,
        _req: HostPluginStatusGetRequest,
    ) -> Result<HostPluginStatusGetResponse> {
        Err(unavailable())
    }

    /// Hook registry — list every hook currently subscribed across plugins.
    async fn hook_list(&self) -> Result<HostHookListResponse> {
        Err(unavailable())
    }

    /// Authorize a configured MCP process or endpoint without starting it,
    /// connecting, saving configuration, or requiring the bridge to be enabled.
    /// Native host callback only; remote plugin transports do not expose this
    /// capability. Call before persisting an enabled connection or testing it.
    async fn require_mcp_server_permission(&self, _spec: HostMcpServerSpec) -> Result<()> {
        Err(unavailable())
    }

    /// Forward an MCP server elicitation request through the host interaction flow.
    async fn mcp_elicitation(
        &self,
        _server: &str,
        _request: agena_domain::mcp_elicitation::McpElicitation,
        _cancellation: tokio_util::sync::CancellationToken,
    ) -> Result<agena_domain::mcp_elicitation::McpElicitationReply> {
        Err(unavailable())
    }

    /// Request a model completion from the built-in MCP bridge for a live tool call.
    async fn mcp_sampling(
        &self,
        _server: &str,
        _request: agena_domain::mcp_sampling::McpSamplingRequest,
        _cancellation: tokio_util::sync::CancellationToken,
    ) -> Result<Option<agena_domain::mcp_sampling::McpSamplingReply>> {
        Err(unavailable())
    }

    /// Invoke a browser view's tool under the bundled MCP bridge's live call.
    async fn call_mcp_app_view_tool(
        &self,
        _target: uuid::Uuid,
        _arguments: serde_json::Map<String, serde_json::Value>,
        _cancellation: tokio_util::sync::CancellationToken,
    ) -> Result<agena_domain::mcp_app_tools::McpAppToolResult> {
        Err(unavailable())
    }

    /// Resolve and authorize a child process's effects under the current
    /// validated host callback. Native host integrations only: this method is
    /// deliberately absent from external plugin RPC transports.
    async fn prepare_process_sandbox(
        &self,
        _resources: HostProcessResources,
    ) -> Result<HostPreparedProcessSandbox> {
        Err(unavailable())
    }

    /// Prepare an application-owned I/O worker with a private working directory.
    /// Only explicit resources participate in fallback declaration checks; a
    /// network request does not require read permission for the project cwd.
    /// Native-only capability, intentionally absent from external plugin RPC.
    async fn prepare_worker_sandbox(
        &self,
        _resources: HostProcessResources,
    ) -> Result<HostPreparedProcessSandbox> {
        Err(unavailable())
    }

    /// Declarative display contribution — contribute or update one contribution
    /// by id. The host decides placement and priority; plugins never target a
    /// location (Phase 6 unified display model).
    async fn display_contribute(&self, _req: HostDisplayContributeRequest) -> Result<()> {
        Err(unavailable())
    }

    /// Declarative display contribution — remove a previously contributed id.
    async fn display_remove(
        &self,
        _req: HostDisplayRemoveRequest,
    ) -> Result<HostDisplayRemoveResponse> {
        Err(unavailable())
    }

    /// Unified notification — tell the user something now. The host decides
    /// surface, priority, and dedupe; plugins never target a location (Phase 6).
    async fn notify(&self, _req: PluginNotifyRequest) -> Result<()> {
        Err(unavailable())
    }

    /// UI theme — register or update a palette.
    async fn ui_theme_register(&self, _req: HostThemeRegisterRequest) -> Result<()> {
        Err(unavailable())
    }

    /// UI theme — list every registered palette.
    async fn ui_theme_list(&self) -> Result<HostThemeListResponse> {
        Err(unavailable())
    }

    /// UI theme — remove a palette by id.
    async fn ui_theme_remove(
        &self,
        _req: HostThemeRemoveRequest,
    ) -> Result<HostThemeRemoveResponse> {
        Err(unavailable())
    }
}

/// Unified imperative notification entry for plugins (Phase 6). Replaces
/// ad-hoc imperative UI hooks as the way a plugin tells the user something
/// now: the host decides surface, priority, and dedupe. Persistent display
/// state uses [`PluginDisplayContribution`] via `host.display_contribute`.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
#[serde(default, deny_unknown_fields)]
/// Request to notify the user from a plugin.
pub struct PluginNotifyRequest {
    /// Optional structured event for shared terminal/browser attention delivery.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attention: Option<crate::AttentionNotification>,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub body: String,
    /// One of `info` | `success` | `warning` | `error`.
    #[serde(skip_serializing_if = "String::is_empty")]
    pub severity: String,
    /// Optional session scope; `None` means global.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session_id: Option<i64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub actions: Vec<PluginNotifyAction>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
/// Action offered in a plugin notification.
pub struct PluginNotifyAction {
    pub label: String,
    pub target: PluginNotifyActionTarget,
}

/// A notification action button. Maps to the domain `ActionTarget` subset
/// that plugins may produce (recovery is app-owned).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
/// Target of a plugin notification action.
pub enum PluginNotifyActionTarget {
    Command {
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        input: Option<serde_json::Value>,
    },
    Navigate {
        route: String,
    },
    Copy {
        text: String,
    },
}

#[derive(Debug, Clone, Copy, serde::Serialize, serde::Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
/// Log level of a plugin log record.
pub enum LogLevel {
    Trace,
    Debug,
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
/// Subscription to runtime events.
pub struct EventSubscription {
    pub id: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
/// Context of a host callback executed on behalf of a plugin.
pub struct HostCallbackContext {
    /// In-process capability for one MCP App to use its original connection.
    #[serde(skip)]
    pub mcp_app: Option<McpAppHostBinding>,
    /// Sender metadata frozen by the host for this execution. Plugins may only
    /// echo it with the matching authority token, never substitute another user.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller: Option<crate::CallerIdentity>,
    /// Trusted host execution mode. This travels with callback authority and
    /// is independent of the model's tool arguments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sandbox_enabled: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_root: Option<String>,
    /// When the active host call originated from a `tool_invoke`, this holds
    /// the plugin-original tool name. Used for per-tool capability scoping
    /// so that capabilities declared by tool A do not implicitly authorize
    /// host calls coming back through tool B.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
    /// Opaque host-issued authority proving that the session/call/workspace/
    /// tool context above originated from the active Host→Plugin call. Plugin
    /// code must treat this as an echo-only capability; inventing or replaying
    /// a token outside the originating call is rejected by the host.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority_token: Option<String>,
    /// Opaque HTTP callback generation selected by the transport. This is only
    /// a routing selector for a registered binding; it grants no authority and
    /// must never contain a callback URL or credential. HTTP drivers overwrite
    /// it from the validated request header at every independent boundary.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_binding_id: Option<String>,
}

tokio::task_local! {
    static HOST_CALLBACK_CONTEXT: HostCallbackContext;
}

/// Patch the enclosing callback context, inheriting any unspecified fields.
/// Independent requests and newly validated authorities should use
/// [`run_in_isolated_host_callback_context`] instead.
pub async fn run_in_host_callback_context<F>(patch: HostCallbackContext, fut: F) -> F::Output
where
    F: Future,
{
    let mut current = current_host_callback_context().unwrap_or_default();
    if let Some(binding) = patch.mcp_app {
        current.mcp_app = Some(binding);
    }
    if let Some(caller) = patch.caller {
        current.caller = Some(caller);
    }
    if let Some(enabled) = patch.sandbox_enabled {
        current.sandbox_enabled = Some(enabled);
    }
    if let Some(plugin_id) = patch.plugin_id {
        current.plugin_id = Some(plugin_id);
    }
    if let Some(session_id) = patch.session_id {
        current.session_id = Some(session_id);
    }
    if let Some(call_id) = patch.call_id {
        current.call_id = Some(call_id);
    }
    if let Some(workspace_root) = patch.workspace_root {
        current.workspace_root = Some(workspace_root);
    }
    if let Some(tool_name) = patch.tool_name {
        current.tool_name = Some(tool_name);
    }
    if let Some(authority_token) = patch.authority_token {
        current.authority_token = Some(authority_token);
    }
    if let Some(http_binding_id) = patch.http_binding_id {
        current.http_binding_id = Some(http_binding_id);
    }
    run_in_isolated_host_callback_context(current, fut).await
}

/// Run with exactly the supplied callback context. Unspecified fields remain
/// absent, so an independent request cannot inherit privileges or an authority
/// token from the enclosing call. The enclosing context is restored afterwards.
pub async fn run_in_isolated_host_callback_context<F>(
    context: HostCallbackContext,
    fut: F,
) -> F::Output
where
    F: Future,
{
    let key = context.session_id.zip(context.call_id);
    agena_async::permission_wait::scope(key, HOST_CALLBACK_CONTEXT.scope(context, fut)).await
}

/// Returns a clone of the task-local [`HostCallbackContext`], if one is active.
pub fn current_host_callback_context() -> Option<HostCallbackContext> {
    HOST_CALLBACK_CONTEXT.try_with(Clone::clone).ok()
}

// ---------------- permission queries ----------------

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
/// One path-access question to the host's effective policy.
pub struct PathPermissionQuery {
    /// Read or write.
    pub kind: PathKind,
    /// The path as the plugin will use it. A relative path resolves against
    /// the session workspace root, exactly as a host tool would resolve it.
    pub path: String,
}

impl PathPermissionQuery {
    /// Creates a read permission query for `path`.
    pub fn read(path: impl Into<String>) -> Self {
        Self {
            kind: PathKind::Read,
            path: path.into(),
        }
    }

    /// Creates a write permission query for `path`.
    pub fn write(path: impl Into<String>) -> Self {
        Self {
            kind: PathKind::Write,
            path: path.into(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "verdict", rename_all = "snake_case")]
/// The effective policy's answer to one permission query.
///
/// A query never waits for a human, so `Ask` cannot mean "a prompt is
/// pending". It means the policy did not approve on its own: the user would
/// have to be asked, and a query cannot ask. Treat it as not approved, or
/// call `HostClient::require_path_permission` / `require_network_permission`,
/// whose runtime implementations run the full approval flow.
pub enum PermissionQuery {
    /// The effective policy approves this outright.
    Allow {},
    /// The effective policy refuses this, and will refuse a host tool call to
    /// the same target too. `reason` is the policy's own explanation.
    Deny { reason: String },
    /// The effective policy would ask the user. Not an approval.
    Ask { reason: String },
}

impl PermissionQuery {
    /// Returns `true` when the effective policy unconditionally allows the target.
    pub fn is_allowed(&self) -> bool {
        matches!(self, Self::Allow {})
    }

    /// The policy's explanation, for either non-approval verdict.
    pub fn reason(&self) -> Option<&str> {
        match self {
            Self::Allow {} => None,
            Self::Deny { reason } | Self::Ask { reason } => Some(reason.as_str()),
        }
    }
}

fn policy_denied_path(request: &PathPermissionQuery, reason: &str) -> PluginError {
    let kind = match request.kind {
        PathKind::Read => "read",
        PathKind::Write => "write",
    };
    let mut error = PluginError::from_kind(
        crate::error::PluginErrorKind::PolicyDenied,
        format!(
            "path {kind} is not permitted for `{}`: {reason}",
            request.path
        ),
    );
    error.diagnostic.data = Some(serde_json::json!({
        "kind": "path",
        "access": kind,
        "path": request.path,
    }));
    error
}

fn policy_denied_network(target: &str, reason: &str) -> PluginError {
    let mut error = PluginError::from_kind(
        crate::error::PluginErrorKind::PolicyDenied,
        format!("network access is not permitted for `{target}`: {reason}"),
    );
    error.diagnostic.data = Some(serde_json::json!({
        "kind": "network",
        "target": target,
    }));
    error
}

// ---------------- ask_user ----------------

#[derive(Debug, Clone, Serialize, Deserialize)]
/// An option offered by an ask-user request.
pub struct AskUserOption {
    pub label: String,
    #[serde(default)]
    pub description: String,
    /// Select this option to enter a custom answer; no other options are required.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub custom: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// A question asked to the user by a plugin.
pub struct AskUserQuestion {
    #[serde(default)]
    pub header: String,
    pub question: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<AskUserOption>,
    #[serde(default)]
    pub multiple: bool,
    #[serde(default)]
    pub allow_custom: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
/// Request to ask the user something.
pub struct AskUserRequest {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub kind: String,
    /// Optional Markdown body shown in the review dialog. The plan approval
    /// review (`kind == "review"`) sets it to the full plan document so the
    /// user can see the plan being approved; other ask_user requests leave it
    /// empty.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body_markdown: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_resolution_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<AskUserQuestion>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default)]
    pub allow_free_text: bool,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
/// Response to an ask-user request.
pub struct AskUserResponse {
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reply: String,
    #[serde(default)]
    pub cancelled: bool,
    #[serde(default)]
    pub timed_out: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub answers: BTreeMap<String, Vec<String>>,
}

// ---------------- agents ----------------

/// Request to launch a child subagent attached to the current session.
#[derive(
    Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema, agena_macros::ToolInput,
)]
#[input(
    trim("name", "prompt"),
    non_empty("name", "prompt"),
    minimum("timeout_ms", 1),
    minimum("max_tokens", 1),
    minimum("max_cost_microusd", 1)
)]
#[serde(deny_unknown_fields)]
pub struct AgentSpawnRequest {
    /// Unique nonnumeric name: 1–64 lowercase letters, digits or underscores; `parent` and `self` are reserved.
    pub name: String,
    /// Scope, constraints, required context and output contracts, and expected final result.
    /// Parent history is not copied; include any chart or UI contract the task needs.
    pub prompt: String,
    /// Exact name from the available subagent profiles. Choose a read-only
    /// profile during planning. Omission uses the configured subagent default.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Start in the parent's checkout or in a separate Git worktree. Worktree
    /// isolation requires a project session and a committed Git revision.
    /// Omission uses the role default. Read-only profiles use a shared checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<agena_domain::AgentIsolation>,
    /// Local Git revision to check out in the isolated worktree. Defaults to HEAD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_base: Option<String>,
    /// Up to eight distinct foreground shell.exec commands, each 1–1024 bytes.
    /// The completion includes recorded exit results or a blocked check.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verification_commands: Vec<String>,
    /// Optional model and execution preferences for the child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<AgentModelSelection>,
    /// Time budget for each child execution in milliseconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    /// Per-execution token budget, retained for followup executions.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    /// Per-execution cost budget in millionths of a US dollar.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_microusd: Option<u64>,
}

/// Optional provider, model, and decoding overrides for a spawned subagent.
#[derive(Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
#[serde(default, deny_unknown_fields)]
pub struct AgentModelSelection {
    pub provider: Option<String>,
    pub adapter: Option<String>,
    pub model: Option<String>,
    pub thinking_mode: Option<String>,
    pub speed_mode: Option<String>,
    pub verbosity: Option<String>,
    pub parallel_tool_calls: Option<bool>,
}

/// Handle describing a spawned or updated child subagent.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentHandle {
    /// Numeric session ID of the child agent.
    pub agent_id: i64,
    /// Name assigned to the child by its parent.
    pub name: String,
    /// Effective role selected for this child.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Checkout information for a child created in a separate Git worktree.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree: Option<agena_domain::AgentWorktree>,
    /// Current lifecycle status of the child.
    pub status: agena_domain::AgentStatus,
}

/// Request to send a mailbox message or followup instruction to another agent.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, agena_macros::ToolInput)]
#[input(trim("target", "message"), non_empty("target", "message"))]
#[serde(deny_unknown_fields)]
pub struct AgentMessageRequest {
    /// An agent_id, a visible agent name, or `parent`.
    pub target: String,
    /// Message or additional task instructions for the recipient.
    pub message: String,
}

/// Request identifying a direct child subagent by numeric ID or visible name.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, agena_macros::ToolInput)]
#[input(trim("target"), non_empty("target"))]
#[serde(deny_unknown_fields)]
pub struct AgentTargetRequest {
    /// Numeric agent ID or visible name of the direct child.
    pub target: String,
}

/// Request to wait for incoming agent messages, user input, or a timeout.
#[derive(
    Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema, agena_macros::ToolInput,
)]
#[input(minimum("timeout_ms", 1), maximum("timeout_ms", 300000))]
#[serde(deny_unknown_fields)]
pub struct AgentWaitRequest {
    /// Defaults to 60 seconds. Wait for messages instead of polling statuses.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
}

/// Acknowledgement returned after queueing an agent message or cancellation.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentMessageReceipt {
    /// Numeric session ID of the recipient or child.
    pub agent_id: i64,
    /// Whether the host accepted the operation. For a message, this confirms queuing.
    pub accepted: bool,
    /// State reported by the host for this operation.
    pub state: String,
}

/// Event that woke a waiting agent from [`HostClient::wait_agent`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AgentWakeReason {
    Message,
    UserInput,
    Timeout,
}

/// Response returned by [`HostClient::wait_agent`].
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema)]
pub struct AgentWaitResponse {
    /// Event that resumed the wait. Messages reach the next model request.
    pub reason: AgentWakeReason,
}

// ---------------- Native Agent Teams ----------------

/// Draft specification for a task on the shared Agent Teams task board.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AgentTeamTaskDraft {
    /// Short action-oriented task title (1–200 characters).
    pub title: String,
    /// Optional detailed specification, acceptance criteria, or file ownership notes.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Optional initial teammate name (or `"lead"`) assigned to this task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// Optional list of existing task IDs that must complete before this task becomes ready.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<String>,
}

/// Request to create a new Agent Team for the active session tree.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, agena_macros::ToolInput)]
#[input(trim("name"), non_empty("name"))]
#[serde(deny_unknown_fields)]
pub struct AgentTeamCreateRequest {
    /// Unique team identifier for this session tree (1–64 ASCII letters, digits, `-`, `_`, or `.`).
    pub name: String,
    /// Optional shared mission or objective visible to the lead and every teammate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub goal: Option<String>,
    /// Optional initial tasks to seed on the shared team task board.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<AgentTeamTaskDraft>,
}

/// Request to inspect the current Agent Team status and task board.
#[derive(
    Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema, agena_macros::ToolInput,
)]
#[serde(default, deny_unknown_fields)]
pub struct AgentTeamStatusRequest {
    /// Include the full task list alongside counts and live member statuses (defaults to true).
    #[serde(default = "default_true")]
    pub include_tasks: bool,
}

/// Request to spawn a new teammate in the active Agent Team.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, agena_macros::ToolInput)]
#[input(
    trim("name", "prompt"),
    non_empty("name", "prompt"),
    minimum("timeout_ms", 1),
    minimum("max_tokens", 1),
    minimum("max_cost_microusd", 1)
)]
#[serde(deny_unknown_fields)]
pub struct AgentTeamSpawnRequest {
    /// Unique nonnumeric teammate name: 1–64 lowercase letters, digits or underscores; `parent`, `lead`, and `self` are reserved.
    pub name: String,
    /// Focused instructions, file ownership, constraints, and expected deliverable for this teammate.
    pub prompt: String,
    /// Role profile from the available subagent catalog (`explore`, `worker`, `reviewer`, or custom).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile: Option<String>,
    /// Optional short label describing this teammate's focus area (e.g. `"backend"`, `"tests"`, `"security"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub specialty: Option<String>,
    /// Optional ready task ID on the shared board to claim automatically for this teammate on launch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    /// Optional workspace isolation mode (`"worktree"` runs this teammate in an isolated Git worktree to prevent concurrent file conflicts).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub isolation: Option<agena_domain::AgentIsolation>,
    /// Local Git revision to check out in the isolated worktree. Defaults to HEAD.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub worktree_base: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub selection: Option<AgentModelSelection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timeout_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_cost_microusd: Option<u64>,
}

/// Request to assign a shared team task to a teammate or the team lead.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, agena_macros::ToolInput)]
#[input(trim("task_id", "assignee"), non_empty("task_id", "assignee"))]
#[serde(deny_unknown_fields)]
pub struct AgentTeamAssignRequest {
    /// Task ID on the shared team board (e.g. `"t1"`).
    pub task_id: String,
    /// Target teammate name, agent_id, or `"lead"`.
    pub assignee: String,
    /// Optional guidance sent to the assignee along with the task brief.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    /// When true (default), notify or wake an idle teammate with the assigned task.
    #[serde(default = "default_true")]
    pub wake: bool,
}

/// Request to add one task or a batch of tasks to the team task board.
#[derive(
    Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema, agena_macros::ToolInput,
)]
#[serde(default, deny_unknown_fields)]
pub struct AgentTeamTaskCreateRequest {
    /// Single task title when creating one task. Omit when using `tasks` batch creation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional single task description.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub description: String,
    /// Optional initial owner for a single task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// Optional blocker task IDs for a single task.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<String>,
    /// Optional batch of tasks to create atomically in one call.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tasks: Vec<AgentTeamTaskDraft>,
}

/// Request to claim a ready task from the shared team task board.
#[derive(
    Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema, agena_macros::ToolInput,
)]
#[serde(default, deny_unknown_fields)]
pub struct AgentTeamTaskClaimRequest {
    /// Specific ready task ID to claim. Omit to atomically claim the next ready unassigned task.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
}

/// Request to update fields, ownership, blockers, or status of a team task.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, agena_macros::ToolInput)]
#[input(trim("task_id"), non_empty("task_id"))]
#[serde(deny_unknown_fields)]
pub struct AgentTeamTaskUpdateRequest {
    /// Task ID to update (e.g. `"t1"`).
    pub task_id: String,
    /// New task status (`pending`, `in_progress`, `completed`, `blocked`, or `cancelled`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<agena_domain::agent_teams::AgentTeamTaskStatus>,
    /// Optional updated task title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// Optional updated task description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Assign or transfer task ownership to a teammate name or `"lead"`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// Clear the current owner when releasing a task back to the pool.
    #[serde(default)]
    pub clear_owner: bool,
    /// Additional blocker task IDs that must finish before this task is ready.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub add_blocked_by: Vec<String>,
    /// Blocker task IDs to remove from `blocked_by`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub remove_blocked_by: Vec<String>,
    /// Concise summary of findings, changes, or verification recorded on completion or block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result_summary: Option<String>,
    /// Notify the team lead mailbox when a teammate marks a task completed or blocked (defaults to true).
    #[serde(default = "default_true")]
    pub notify_lead: bool,
}

/// Request to send a direct message to a teammate or the team lead.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, agena_macros::ToolInput)]
#[input(trim("to", "message"), non_empty("to", "message"))]
#[serde(deny_unknown_fields)]
pub struct AgentTeamMessageRequest {
    /// Teammate name, agent_id, `"lead"`, or `"parent"`.
    pub to: String,
    /// Message text to deliver.
    pub message: String,
    /// When called by the team lead, wake an idle teammate via followup instead of only queueing mailbox delivery.
    #[serde(default)]
    pub wake: bool,
}

/// Request to broadcast a message to all active peers in the team.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, agena_macros::ToolInput)]
#[input(trim("message"), non_empty("message"))]
#[serde(deny_unknown_fields)]
pub struct AgentTeamBroadcastRequest {
    /// Message text to deliver to all active peers in the team.
    pub message: String,
    /// When sent by a teammate, also deliver a copy to the team lead (defaults to true).
    #[serde(default = "default_true")]
    pub include_lead: bool,
    /// When called by the team lead, wake idle teammates via followup instead of only queueing mailbox delivery.
    #[serde(default)]
    pub wake: bool,
}

/// Request to stop one or all teammates and optionally disband the team.
#[derive(
    Debug, Clone, Default, Serialize, Deserialize, schemars::JsonSchema, agena_macros::ToolInput,
)]
#[serde(default, deny_unknown_fields)]
pub struct AgentTeamShutdownRequest {
    /// Specific teammate name or agent_id to stop. Omit to stop all active teammates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    /// Mark the team disbanded after stopping teammates and clear the session's active team binding.
    #[serde(default)]
    pub disband: bool,
    /// Optional final summary recorded when shutting down or disbanding the team.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
}

/// Request to inspect the Git diff of a teammate's isolated worktree.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, agena_macros::ToolInput)]
#[input(trim("target"), non_empty("target"))]
#[serde(deny_unknown_fields)]
pub struct AgentTeamWorktreeDiffRequest {
    /// Teammate name or agent_id whose isolated Git worktree should be inspected.
    pub target: String,
}

/// Request to check or integrate a teammate's isolated worktree into the lead workspace.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, agena_macros::ToolInput)]
#[input(trim("target"), non_empty("target"))]
#[serde(deny_unknown_fields)]
pub struct AgentTeamWorktreeIntegrateRequest {
    /// Teammate name or agent_id whose isolated Git worktree changes should be checked or integrated into the lead workspace.
    pub target: String,
    /// When true, dry-run conflict and file-collision checks without modifying the lead workspace.
    #[serde(default)]
    pub check_only: bool,
    /// When true, remove the teammate's worktree once changes integrate cleanly.
    #[serde(default)]
    pub cleanup_after: bool,
}

/// Request to discard a teammate's isolated Git worktree.
#[derive(Debug, Clone, Serialize, Deserialize, schemars::JsonSchema, agena_macros::ToolInput)]
#[input(trim("target"), non_empty("target"))]
#[serde(deny_unknown_fields)]
pub struct AgentTeamWorktreeDiscardRequest {
    /// Teammate name or agent_id whose isolated Git worktree should be discarded.
    pub target: String,
    /// Force removal even when the worktree contains uncommitted edits or commits (defaults to true).
    #[serde(default = "default_true")]
    pub force: bool,
}

/// Tagged union of built-in Agent Teams operations routed through
/// [`HostClient::team_operation`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum AgentTeamOperation {
    Create(AgentTeamCreateRequest),
    Status(AgentTeamStatusRequest),
    Spawn(AgentTeamSpawnRequest),
    Assign(AgentTeamAssignRequest),
    TaskCreate(AgentTeamTaskCreateRequest),
    TaskClaim(AgentTeamTaskClaimRequest),
    TaskUpdate(AgentTeamTaskUpdateRequest),
    Message(AgentTeamMessageRequest),
    Broadcast(AgentTeamBroadcastRequest),
    Wait(AgentWaitRequest),
    Shutdown(AgentTeamShutdownRequest),
    WorktreeDiff(AgentTeamWorktreeDiffRequest),
    WorktreeIntegrate(AgentTeamWorktreeIntegrateRequest),
    WorktreeDiscard(AgentTeamWorktreeDiscardRequest),
}

fn default_true() -> bool {
    true
}

// ---------------- list_tools ----------------

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Descriptor of a tool visible to a plugin.
pub struct ToolDescriptor {
    pub name: String,
    /// Fully qualified plugin id that publishes this tool, e.g. `agena.fs`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_schema: Option<serde_json::Value>,
}

/// Session information visible to a plugin.
///
/// This *is* the HTTP `SessionResource`, not a parallel declaration: a plugin
/// and a browser client read one session from the same shape, so neither
/// surface can drift from the other.
pub type HostSession = agena_session_api::resource::SessionResource;

#[cfg(test)]
mod host_session_scope_tests {
    use super::HostSession;

    #[test]
    fn session_workspace_preserves_global_and_project_scope() {
        let mut session = HostSession {
            id: 1,
            parent_id: None,
            depth: 0,
            root_id: 1,
            workspace_id: None,
            title: "Bot".into(),
            external_agent: None,
            owner_bot_id: None,
            owner_surface: None,
            favorite: false,
            pinned: false,
            version: 1,
            relation_kind: agena_domain::SessionRelationKind::Root,
            lifecycle_state: agena_domain::SessionLifecycleState::Ready,
            state: Default::default(),
            source_cutoff_seq_global: None,
            source_message_id: None,
            is_subagent: false,
            agent_name: None,
            agent_status: None,
            created_at: chrono::DateTime::<chrono::Utc>::from_timestamp_millis(0).unwrap(),
            updated_at: chrono::DateTime::<chrono::Utc>::from_timestamp_millis(0).unwrap(),
            message_count: 0,
            child_session_count: 0,
            last_message_at: None,
        };
        let global = serde_json::to_value(&session).unwrap();
        assert!(global["workspace_id"].is_null());
        assert_eq!(
            serde_json::from_value::<HostSession>(global).unwrap(),
            session
        );
        session.workspace_id = Some(42);
        let project = serde_json::to_value(&session).unwrap();
        assert_eq!(project["workspace_id"], 42);
        assert_eq!(
            serde_json::from_value::<HostSession>(project).unwrap(),
            session
        );
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
/// Request for host context status.
pub struct HostContextStatusRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Host context status response.
pub struct HostContextStatusResponse {
    pub session_id: i64,
    pub current_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub measured_prompt_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub projected_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_limit_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_tokens: Option<u64>,
    pub reserved_tokens: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_context_window_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_max_input_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_adapter_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verbosity: Option<String>,
    pub prompt_window_generation: u64,
    pub compacted: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_compaction_before_tokens: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_compaction_after_tokens: Option<u64>,
    pub auto_compaction_disabled: bool,
    pub consecutive_compaction_failures: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
/// Request to fetch session information from the host.
pub struct HostGetSessionRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Response with session information from the host.
pub struct HostGetSessionResponse {
    pub session: HostSession,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Request to rename a session.
pub struct HostRenameSessionRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<i64>,
    pub title: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Response of a session rename.
pub struct HostRenameSessionResponse {
    pub session: HostSession,
}

/// Sensitive, native-only connection for the three bundled provider plugins.
/// It is intentionally neither serializable nor printable with credentials.
#[derive(Clone)]
pub struct BuiltinProviderConnection {
    pub provider_id: String,
    pub base_url: String,
    pub messages_url: Option<String>,
    pub realtime_ws_url: Option<String>,
    pub headers: std::collections::BTreeMap<String, String>,
    pub model: Option<String>,
    pub timeout_secs: u64,
    pub connect_timeout_secs: u64,
    /// Used only to authenticate local provider-file receipts.
    pub receipt_key: String,
}

impl std::fmt::Debug for BuiltinProviderConnection {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("BuiltinProviderConnection")
            .field("provider_id", &self.provider_id)
            .field("model", &self.model)
            .finish_non_exhaustive()
    }
}

// ---------------- direct provider image execution ----------------

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
/// Operation performed by an image execution.
pub enum HostImageOperation {
    Generate,
    Edit,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "source", rename_all = "snake_case", deny_unknown_fields)]
/// Input of an image execution.
pub enum HostImageInput {
    /// Workspace-relative or absolute local path. The host resolves it using
    /// the callback-scoped tool executor and requires an existing read grant.
    Path { path: String },
    /// Already-materialized attachment. Only base64/data-url/local-path image
    /// sources are accepted; URL and provider file-id sources are rejected.
    Attachment { attachment: AttachmentItem },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
/// Request to execute an image operation.
pub struct HostImageExecuteRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<i64>,
    pub operation: HostImageOperation,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<HostImageInput>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub moderation: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
/// Response of an image execution.
pub struct HostImageExecuteResponse {
    pub operation: HostImageOperation,
    pub provider_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_id: Option<String>,
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revised_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<AttachmentItem>,
}

// ---------------- monitor ----------------

// ---------------- command registry ----------------

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Request to register a command in the host command registry.
pub struct HostCommandRegisterRequest {
    pub command: CommandDefinition,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Request to update a registered command.
pub struct HostCommandUpdateRequest {
    pub command: CommandDefinition,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Request to remove a registered command.
pub struct HostCommandRemoveRequest {
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Response of a command registry mutation. Commands carry no model-facing
/// alias, so the response reports the command itself rather than a name.
pub struct HostCommandMutationResponse {
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<CommandDefinition>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Response listing the commands visible to the caller's scope.
pub struct HostRegisteredCommandListResponse {
    pub generation: u64,
    pub commands: Vec<CommandDefinition>,
}

// ---------------- tool registry ----------------

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Request to register a tool in the host tool registry.
pub struct HostToolRegisterRequest {
    pub tool: ToolDefinition,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Request to update a registered tool.
pub struct HostToolUpdateRequest {
    pub tool: ToolDefinition,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Request to remove a registered tool.
pub struct HostToolRemoveRequest {
    pub name: String,
    #[serde(default)]
    pub by_model_name: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Response of a tool registry mutation.
pub struct HostToolMutationResponse {
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<ToolDefinition>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<ToolRegistryChangedEvent>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
/// Kind of a tool registry change.
pub enum ToolRegistryChangeKind {
    Registered,
    Updated,
    Removed,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
/// Event emitted when the tool registry changes.
pub struct ToolRegistryChangedEvent {
    pub kind: ToolRegistryChangeKind,
    pub generation: u64,
    pub timestamp_ms: i64,
    pub plugin: PluginKey,
    pub tool_key: ToolKey,
    /// Opaque capability visibility scope. Absent means the mutation is
    /// plugin-global; session-scoped dynamic tools carry `session:<id>`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool: Option<ToolDefinition>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Descriptor of a tool registered in the host registry.
pub struct HostRegisteredToolDescriptor {
    pub plugin: PluginKey,
    pub tool_key: ToolKey,
    pub tool: ToolDefinition,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Response listing registered tools.
pub struct HostRegisteredToolListResponse {
    pub generation: u64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<HostRegisteredToolDescriptor>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_event: Option<ToolRegistryChangedEvent>,
}

// ---------------- plugin storage ----------------

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
/// Scope of a plugin storage record.
pub enum HostStorageScope {
    Session,
    Workspace,
    #[default]
    Global,
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
/// Visibility of a plugin storage record.
pub enum HostStorageVisibility {
    #[default]
    Private,
    Shared,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Request to get a storage record.
pub struct HostStorageGetRequest {
    #[serde(default)]
    pub scope: HostStorageScope,
    #[serde(default)]
    pub visibility: HostStorageVisibility,
    pub namespace: String,
    pub key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Response with a storage record.
pub struct HostStorageGetResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Request to set a storage record.
pub struct HostStorageSetRequest {
    #[serde(default)]
    pub scope: HostStorageScope,
    #[serde(default)]
    pub visibility: HostStorageVisibility,
    pub namespace: String,
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Request to delete a storage record.
pub struct HostStorageDeleteRequest {
    #[serde(default)]
    pub scope: HostStorageScope,
    #[serde(default)]
    pub visibility: HostStorageVisibility,
    pub namespace: String,
    pub key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
/// Request to list storage records.
pub struct HostStorageListRequest {
    #[serde(default)]
    pub scope: HostStorageScope,
    #[serde(default)]
    pub visibility: HostStorageVisibility,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub namespace: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prefix: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
/// Response listing storage records.
pub struct HostStorageListResponse {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub records: Vec<HostStorageRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// A plugin storage record.
pub struct HostStorageRecord {
    pub namespace: String,
    pub key: String,
}

// ---------------- plugin secrets ----------------

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Request to get a plugin secret.
pub struct HostSecretGetRequest {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Response with a plugin secret.
pub struct HostSecretGetResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub value: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Request to set a plugin secret.
pub struct HostSecretSetRequest {
    pub name: String,
    pub value: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Request to delete a plugin secret.
pub struct HostSecretDeleteRequest {
    pub name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
/// Response listing plugin secret names.
pub struct HostSecretListResponse {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub names: Vec<String>,
}

// ---------------- plugin status ----------------

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Status of a plugin as seen by the host.
pub struct HostPluginStatus {
    pub plugin_id: PluginKey,
    pub kind: String,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default)]
    pub restart_count: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_exit_code: Option<i32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_restart_at_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<agena_failure::UserProblem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
/// Response listing plugin statuses.
pub struct HostPluginStatusListResponse {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub statuses: Vec<HostPluginStatus>,
}

/// One loaded plugin's manifest metadata plus its tool names, used for
/// plugin discovery.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HostPluginDescriptor {
    pub plugin_id: PluginKey,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default)]
    pub version: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Canonical names of every execution tool this plugin publishes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
/// Response listing plugins.
pub struct HostPluginListResponse {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub plugins: Vec<HostPluginDescriptor>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Request for the status of one plugin.
pub struct HostPluginStatusGetRequest {
    pub plugin_id: PluginKey,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
/// Response with the status of one plugin.
pub struct HostPluginStatusGetResponse {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<HostPluginStatus>,
}

// ---------------- lsp ----------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
/// Response listing LSP servers.
pub struct HostLspListServersResponse {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub servers: Vec<HostLspServer>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Descriptor of an LSP server.
pub struct HostLspServer {
    pub name: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub args: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_extensions: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub executable: Option<String>,
    /// File-system lookup only; does not certify startup or language support.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command_available: Option<bool>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub root_markers: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub running_roots: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// An LSP diagnostic.
pub struct HostLspDiagnostic {
    pub uri: String,
    pub severity: String,
    pub message: String,
    pub start_line: u32,
    pub start_character: u32,
    pub end_line: u32,
    pub end_character: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
}

// ---------------- scheduler ----------------

// ---------------- hooks ----------------

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
/// Response listing host hook registrations.
pub struct HostHookListResponse {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<HostHookRegistration>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// A host hook registration of a plugin.
pub struct HostHookRegistration {
    pub plugin_id: PluginKey,
    pub trust_level: String,
    pub trust_status: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provenance: Vec<String>,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manifest_hash: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub hooks: Vec<HostHookDescriptor>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Descriptor of a registered hook.
pub struct HostHookDescriptor {
    pub name: String,
    /// Every registered handler must be self-documenting.
    pub handler_id: String,
    pub summary: String,
    pub help: String,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub translations: BTreeMap<String, crate::HookHandlerTranslation>,
    pub priority: i32,
    pub filters: crate::HookHandlerFilters,
    pub is_async: bool,
    #[serde(default)]
    pub enabled: bool,
    pub trust_level: String,
    pub trust_status: String,
    pub source: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub current_hash: Option<String>,
}

// ---------------- mcp ----------------

// ---------------- UI: declarative display contribution / theme ----------------

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Request to contribute a display block.
pub struct HostDisplayContributeRequest {
    pub contribution: PluginDisplayContribution,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Request to remove a display block.
pub struct HostDisplayRemoveRequest {
    pub contribution_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
/// Response of removing a display block.
pub struct HostDisplayRemoveResponse {
    pub removed: bool,
}

/// Acceptance response returned by [`HostClient::request_config_reload`].
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostConfigReloadRequestResponse {
    pub task_id: String,
    /// False means another request from this originating call already queued it.
    pub started: bool,
}

/// Request to query the status of a queued configuration reload task.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostConfigReloadStatusRequest {
    pub task_id: String,
}

/// Status snapshot for a previously queued configuration reload task.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HostConfigReloadStatusResponse {
    pub task_id: String,
    pub state: HostConfigReloadState,
}

/// Lifecycle state of an asynchronous host configuration reload task.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case", deny_unknown_fields)]
pub enum HostConfigReloadState {
    /// Includes waiting for the originating call to finish.
    Running {},
    Succeeded {},
    Failed {
        problem: agena_failure::UserProblem,
    },
    Cancelled {},
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// A theme palette contributed by a plugin.
pub struct HostThemePalette {
    pub id: String,
    pub plugin_id: PluginKey,
    pub display_name: String,
    pub colors: PluginTerminalThemeColors,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Request to register a theme palette.
pub struct HostThemeRegisterRequest {
    pub id: String,
    pub display_name: String,
    pub colors: PluginTerminalThemeColors,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Request to remove a theme palette.
pub struct HostThemeRemoveRequest {
    pub id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
/// Response of removing a theme palette.
pub struct HostThemeRemoveResponse {
    pub removed: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
/// Response listing theme palettes.
pub struct HostThemeListResponse {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub themes: Vec<HostThemePalette>,
}

/// Default impl returning `HostUnavailable` for every callback. Use in tests.
pub struct NoopHostClient;

#[async_trait]
impl HostClient for NoopHostClient {
    async fn log(&self, _l: LogLevel, _m: String, _f: serde_json::Value) {}

    async fn publish_event(&self, _: EventEnvelope) -> Result<()> {
        Err(unavailable())
    }

    async fn subscribe_events(&self, _: EventFilter) -> Result<EventSubscription> {
        Err(unavailable())
    }

    async fn read_config(&self, _: Option<String>) -> Result<serde_json::Value> {
        Err(unavailable())
    }

    async fn invoke_tool(&self, _: String, _: serde_json::Value) -> Result<ToolInvokeOutput> {
        Err(unavailable())
    }
}

fn unavailable() -> PluginError {
    PluginError::from_kind(
        crate::error::PluginErrorKind::HostUnavailable,
        "host is unavailable for this plugin",
    )
}

#[cfg(test)]
mod agent_profile_contract_tests {
    use super::{AgentHandle, AgentSpawnRequest};

    #[test]
    fn agent_spawn_profile_is_optional_for_existing_callers_and_exposed_in_schema() {
        let old: AgentSpawnRequest = serde_json::from_value(serde_json::json!({
            "name":"research", "prompt":"Find the call sites"
        }))
        .unwrap();
        assert!(old.profile.is_none());
        let selected: AgentSpawnRequest = serde_json::from_value(serde_json::json!({
            "name":"research", "prompt":"Find the call sites", "profile":"explore"
        }))
        .unwrap();
        assert_eq!(selected.profile.as_deref(), Some("explore"));
        let schema = serde_json::to_value(schemars::schema_for!(AgentSpawnRequest)).unwrap();
        assert!(schema["properties"].get("profile").is_some());
        assert!(schema["properties"].get("read_only").is_none());
        assert!(
            serde_json::from_value::<AgentSpawnRequest>(serde_json::json!({
                "name":"research", "prompt":"Find the call sites", "read_only":true
            }))
            .is_err()
        );
        assert!(
            !schema["required"]
                .as_array()
                .unwrap()
                .iter()
                .any(|value| value == "profile")
        );
    }

    #[test]
    fn agent_handles_accept_old_payloads_and_report_the_selected_profile() {
        let mut handle: AgentHandle = serde_json::from_value(serde_json::json!({
            "agent_id":1,"name":"research","status":"running"
        }))
        .unwrap();
        assert!(handle.profile.is_none());
        handle.profile = Some("explore".into());
        assert_eq!(serde_json::to_value(handle).unwrap()["profile"], "explore");
    }
}
