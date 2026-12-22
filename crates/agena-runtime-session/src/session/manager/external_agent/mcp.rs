use std::net::Ipv4Addr;

use agena_domain::{AttachmentSource, ToolInvocation, text::truncate_utf8_prefix};
use agena_mcp_server::{
    CallToolParams, CallToolResult, ContentBlock, McpServerBackend, McpServerError,
    ResourceContents, ToolApiAction, ToolDescriptor, dispatch_tool_api, text_error, text_result,
    tool_api_descriptors,
};
use agena_provider::{
    CompletionInputAttachment, CompletionInputAttachmentKind, CompletionInputAttachmentSource,
};
use agena_tool_api::ToolApiCatalog;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use axum::{
    Router,
    extract::{Request, State},
    http::{StatusCode, header},
    middleware::{self, Next},
    response::{IntoResponse, Response},
};
use tokio::{
    net::TcpListener,
    sync::{RwLock, watch},
    task::JoinHandle,
    time::Instant,
};
use tokio_util::sync::DropGuard;

use super::*;
use crate::session::kernel::{input::tool_result, run_read_budget};

mod sse;
mod stdio;
pub(super) use stdio::PersistentStdio;

#[derive(Clone)]
struct Scope {
    turn: Arc<ExternalTurn>,
    closing: CancellationToken,
    calls: Arc<RwLock<()>>,
    activity: watch::Sender<ToolActivity>,
}

#[derive(Clone, Copy, Default)]
pub(super) struct ToolActivity {
    pub(super) active: usize,
    pub(super) finished_at: Option<Instant>,
}

struct ActiveCall(watch::Sender<ToolActivity>);

impl Drop for ActiveCall {
    fn drop(&mut self) {
        self.0.send_modify(|activity| {
            activity.active -= 1;
            activity.finished_at = Some(Instant::now());
        });
    }
}

#[derive(Clone)]
pub(super) struct ToolProgress {
    pub(super) activity: watch::Receiver<ToolActivity>,
    calls: Arc<RwLock<()>>,
    closing: CancellationToken,
}

impl ToolProgress {
    pub(super) fn revoke_if_idle(&self) -> bool {
        let Ok(_exclusive) = self.calls.try_write() else {
            return false;
        };
        self.closing.cancel();
        true
    }
}

pub(super) struct Bridge {
    scope: Scope,
    _guard: DropGuard,
    transport: Transport,
}

#[derive(Clone, Copy)]
pub(super) enum Kind {
    Http,
    Sse,
    Stdio { typed: bool },
    Acp,
}

type ActiveBackendSlot = Arc<std::sync::RwLock<Option<Backend>>>;

/// Long-lived local HTTP MCP endpoint owned by a warm `AcpClient`.
///
/// Reusing the exact same `127.0.0.1:<port>/mcp` URL and `Authorization` header
/// across warm-reclaimed turns prevents `agy` from seeing a colliding `"agena"`
/// MCP server config and spawning suffixed duplicates (`agena_<8hex>`).
///
/// Between turns `active` is cleared so `SwitchableBackend` refuses any
/// `call_tool` invocation ("The Agena turn has ended."), while protocol-level
/// keepalives (`ping`, `tools/list`, Streamable HTTP SSE reconnects) keep
/// succeeding instead of tripping a fatal `401 Unauthorized` on the client.
pub(super) struct PersistentHttp {
    descriptor: Value,
    active: ActiveBackendSlot,
    shutdown: CancellationToken,
    server: JoinHandle<std::io::Result<()>>,
}

impl PersistentHttp {
    async fn start() -> Result<Self, AppError> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let authorization = format!("Bearer {}", uuid::Uuid::new_v4());
        let shutdown = CancellationToken::new();
        let active: ActiveBackendSlot = Arc::new(std::sync::RwLock::new(None));
        let config = rmcp::transport::StreamableHttpServerConfig::default()
            .with_json_response(true)
            .with_allowed_origins([origin.clone()])
            .with_cancellation_token(shutdown.clone());
        let service =
            agena_mcp_server::streamable_http_service(SwitchableBackend(active.clone()), config);
        let descriptor = json!({
            "type": "http", "name": "agena", "url": format!("{origin}/mcp"),
            "headers": [{"name": "Authorization", "value": authorization}]
        });
        let app =
            Router::new()
                .route_service("/mcp", service)
                .layer(middleware::from_fn_with_state(
                    (shutdown.clone(), authorization, origin),
                    authorize,
                ));
        let server_shutdown = shutdown.clone();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(server_shutdown.cancelled_owned())
                .await
        });
        Ok(Self {
            descriptor,
            active,
            shutdown,
            server,
        })
    }

    fn attach(&self, backend: Backend) -> PersistentLease {
        *self.active.write().unwrap_or_else(|e| e.into_inner()) = Some(backend);
        PersistentLease {
            descriptor: self.descriptor.clone(),
            active: self.active.clone(),
        }
    }

    pub(super) async fn close(mut self) {
        *self.active.write().unwrap_or_else(|e| e.into_inner()) = None;
        self.shutdown.cancel();
        if tokio::time::timeout(Duration::from_millis(500), &mut self.server)
            .await
            .is_err()
        {
            self.server.abort();
        }
    }
}

impl Drop for PersistentHttp {
    fn drop(&mut self) {
        *self.active.write().unwrap_or_else(|e| e.into_inner()) = None;
        self.shutdown.cancel();
        self.server.abort();
    }
}

struct PersistentLease {
    descriptor: Value,
    active: ActiveBackendSlot,
}

impl PersistentLease {
    fn detach(&self) {
        *self.active.write().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

impl Drop for PersistentLease {
    fn drop(&mut self) {
        self.detach();
    }
}

enum Transport {
    Local {
        descriptor: Value,
        server: JoinHandle<std::io::Result<()>>,
    },
    PersistentLocal(PersistentLease),
    Acp(AcpEndpoint),
}

#[derive(Clone)]
pub(super) struct AcpEndpoint {
    id: String,
    backend: Backend,
}

impl AcpEndpoint {
    pub(super) fn matches(&self, id: &Value) -> bool {
        id.as_str() == Some(self.id.as_str())
    }

    pub(super) async fn respond(
        &self,
        method: &str,
        params: Value,
        withdrawal: CancellationToken,
    ) -> Result<Value, AppError> {
        const REVISION: &str = "2026-07-28";
        let error = |code, message: &str| json!({"error":{"code":code,"message":message}});
        if withdrawal.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        if method != "server/discover"
            && params
                .pointer("/_meta/io.modelcontextprotocol~1protocolVersion")
                .and_then(Value::as_str)
                != Some(REVISION)
        {
            return Ok(error(-32602, "MCP-over-ACP requires MCP 2026-07-28"));
        }
        let result = match method {
            "ping" => Ok(json!({})),
            "server/discover" => Ok(json!({
                "supportedVersions": [REVISION],
                "capabilities": {"tools": {}},
                "ttlMs": 0,
                "cacheScope": "private",
                "_meta": {"io.modelcontextprotocol/serverInfo": {
                    "name": "agena", "version": env!("CARGO_PKG_VERSION")
                }}
            })),
            "tools/list" => self
                .backend
                .list_tools()
                .await
                .map(|tools| json!({"tools": tools})),
            "tools/call" => {
                let Ok(params) = serde_json::from_value::<CallToolParams>(params) else {
                    return Ok(error(-32602, "Invalid MCP tool arguments"));
                };
                self.backend
                    .call_tool_with_cancellation(params, withdrawal)
                    .await
                    .and_then(|result| Ok(serde_json::to_value(result)?))
            }
            _ => return Ok(error(-32601, "MCP method not found")),
        };
        Ok(match result {
            Ok(mut value) => {
                value["resultType"] = json!("complete");
                json!({"result": value})
            }
            Err(McpServerError::InvalidParams(detail)) => {
                let cleaned: String = detail
                    .chars()
                    .map(|ch| if ch.is_control() { ' ' } else { ch })
                    .collect();
                let trimmed = cleaned.trim();
                let msg = if trimmed.is_empty() {
                    "Invalid MCP tool request"
                } else {
                    truncate_utf8_prefix(trimmed, 512).text
                };
                error(-32602, msg)
            }
            Err(McpServerError::NotFound(_)) => error(-32602, "Requested MCP tool was not found"),
            Err(McpServerError::Cancelled) => return Err(AppError::Cancelled),
            Err(_) => error(-32603, "Agena could not complete the MCP request"),
        })
    }
}

impl Bridge {
    pub(super) async fn start(
        turn: Arc<ExternalTurn>,
        kind: Kind,
        relay_socket: Option<&std::path::Path>,
        persistent_http: &mut Option<PersistentHttp>,
        persistent_stdio: &mut Option<PersistentStdio>,
    ) -> Result<Self, AppError> {
        let catalog = super::super::tool_api::catalog(&turn.executor).await;
        let scope = Scope {
            closing: turn.control.cancel.child_token(),
            turn,
            calls: Default::default(),
            activity: watch::Sender::new(ToolActivity::default()),
        };
        let backend = Backend {
            scope: scope.clone(),
            catalog: Arc::new(catalog),
        };
        let transport = match kind {
            Kind::Acp => Transport::Acp(AcpEndpoint {
                id: uuid::Uuid::new_v4().to_string(),
                backend,
            }),
            Kind::Http => {
                if persistent_http.is_none() {
                    *persistent_http = Some(PersistentHttp::start().await?);
                }
                Transport::PersistentLocal(
                    persistent_http
                        .as_ref()
                        .expect("persistent HTTP MCP endpoint started")
                        .attach(backend),
                )
            }
            Kind::Sse => Self::http(&scope, backend, true).await?,
            Kind::Stdio { typed } => {
                if persistent_stdio.is_none() {
                    *persistent_stdio = Some(PersistentStdio::start(typed, relay_socket).await?);
                }
                Transport::PersistentLocal(
                    persistent_stdio
                        .as_ref()
                        .expect("persistent stdio MCP relay started")
                        .attach(backend),
                )
            }
        };
        Ok(Self {
            _guard: scope.closing.clone().drop_guard(),
            scope,
            transport,
        })
    }

    async fn http(
        scope: &Scope,
        backend: Backend,
        legacy_sse: bool,
    ) -> Result<Transport, AppError> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let origin = format!("http://{}", listener.local_addr()?);
        let authorization = format!("Bearer {}", uuid::Uuid::new_v4());
        let (app, kind, path) = if legacy_sse {
            (sse::router(backend, scope.closing.clone()), "sse", "/sse")
        } else {
            let config = rmcp::transport::StreamableHttpServerConfig::default()
                .with_json_response(true)
                .with_allowed_origins([origin.clone()])
                .with_cancellation_token(scope.closing.clone());
            let service = agena_mcp_server::streamable_http_service(backend, config);
            (Router::new().route_service("/mcp", service), "http", "/mcp")
        };
        let descriptor = json!({
            "type": kind, "name": "agena", "url": format!("{origin}{path}"),
            "headers": [{"name": "Authorization", "value": authorization}]
        });
        let app = app.layer(middleware::from_fn_with_state(
            (scope.closing.clone(), authorization, origin),
            authorize,
        ));
        let closing = scope.closing.clone();
        let server = tokio::spawn(async move {
            axum::serve(listener, app)
                .with_graceful_shutdown(closing.cancelled_owned())
                .await
        });
        Ok(Transport::Local { descriptor, server })
    }

    pub(super) fn descriptor(&self) -> Value {
        match &self.transport {
            Transport::Acp(endpoint) => {
                json!({"type": "acp", "name": "agena", "serverId": endpoint.id})
            }
            Transport::Local { descriptor, .. } => descriptor.clone(),
            Transport::PersistentLocal(lease) => lease.descriptor.clone(),
        }
    }

    pub(super) fn acp_endpoint(&self) -> Option<AcpEndpoint> {
        match &self.transport {
            Transport::Acp(endpoint) => Some(endpoint.clone()),
            Transport::Local { .. } | Transport::PersistentLocal(_) => None,
        }
    }

    pub(super) fn tool_progress(&self) -> ToolProgress {
        ToolProgress {
            activity: self.scope.activity.subscribe(),
            calls: self.scope.calls.clone(),
            closing: self.scope.closing.clone(),
        }
    }

    pub(super) async fn close(mut self) {
        self.scope.closing.cancel();
        // An ACP prompt normally stops after consuming all its tool results.
        // If the child exits early, cancel and drain accepted effects before
        // the attempt loses ownership. A dropped HTTP waiter cannot skip this.
        drop(self.scope.calls.write().await);
        match &mut self.transport {
            Transport::Local { server, .. } => {
                if tokio::time::timeout(Duration::from_millis(500), &mut *server)
                    .await
                    .is_err()
                {
                    server.abort();
                }
            }
            Transport::PersistentLocal(lease) => {
                lease.detach();
            }
            Transport::Acp(_) => {}
        }
    }
}

async fn authorize(
    State((closing, authorization, origin)): State<(CancellationToken, String, String)>,
    request: Request,
    next: Next,
) -> Response {
    if closing.is_cancelled()
        || request
            .headers()
            .get(header::AUTHORIZATION)
            .map(|value| value.as_bytes())
            != Some(authorization.as_bytes())
    {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    if request
        .headers()
        .get(header::ORIGIN)
        .is_some_and(|value| value.as_bytes() != origin.as_bytes())
    {
        return StatusCode::FORBIDDEN.into_response();
    }
    next.run(request).await
}

#[derive(Clone)]
struct SwitchableBackend(ActiveBackendSlot);

#[async_trait::async_trait]
impl McpServerBackend for SwitchableBackend {
    async fn list_tools(&self) -> Result<Vec<ToolDescriptor>, McpServerError> {
        Ok(tool_api_descriptors())
    }

    async fn call_tool(&self, params: CallToolParams) -> Result<CallToolResult, McpServerError> {
        let backend = self.0.read().unwrap_or_else(|e| e.into_inner()).clone();
        match backend {
            Some(backend) => backend.call_tool_scoped(params, None).await,
            None => Ok(text_error("The Agena turn has ended.")),
        }
    }

    async fn call_tool_with_cancellation(
        &self,
        params: CallToolParams,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, McpServerError> {
        let backend = self.0.read().unwrap_or_else(|e| e.into_inner()).clone();
        match backend {
            Some(backend) => backend.call_tool_scoped(params, Some(cancel)).await,
            None => Ok(text_error("The Agena turn has ended.")),
        }
    }
}

#[derive(Clone)]
struct Backend {
    scope: Scope,
    catalog: Arc<ToolApiCatalog>,
}

#[async_trait::async_trait]
impl McpServerBackend for Backend {
    async fn list_tools(&self) -> Result<Vec<ToolDescriptor>, McpServerError> {
        Ok(tool_api_descriptors())
    }

    async fn call_tool(&self, params: CallToolParams) -> Result<CallToolResult, McpServerError> {
        self.call_tool_scoped(params, None).await
    }

    async fn call_tool_with_cancellation(
        &self,
        params: CallToolParams,
        cancel: CancellationToken,
    ) -> Result<CallToolResult, McpServerError> {
        self.call_tool_scoped(params, Some(cancel)).await
    }
}

impl Backend {
    async fn call_tool_scoped(
        &self,
        params: CallToolParams,
        request_cancel: Option<CancellationToken>,
    ) -> Result<CallToolResult, McpServerError> {
        let turn = self.scope.turn.clone();
        let guard = self.scope.calls.clone().read_owned().await;
        if request_cancel
            .as_ref()
            .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(McpServerError::Cancelled);
        }
        if self.scope.closing.is_cancelled() {
            return Ok(text_error("The Agena turn has ended."));
        }
        let tool_name = params.name.clone();
        let tool_input = params
            .arguments
            .clone()
            .filter(Value::is_object)
            .unwrap_or_else(|| json!({}));
        let request = match dispatch_tool_api(&self.catalog, params)? {
            ToolApiAction::Respond(response) => {
                let output_text = response.output_text.clone();
                if let Err(error) = turn
                    .record_protocol_response(tool_name, tool_input, response)
                    .await
                {
                    tracing::warn!(%error, "failed to record ACP MCP protocol tool call");
                }
                return Ok(text_result(output_text));
            }
            ToolApiAction::Execute(request) => request,
        };
        let target = self
            .catalog
            .resolve_tool(&request.tool)
            .ok_or(McpServerError::NotFound(request.tool))?;
        let input = Value::from(request.input.clone());
        let invocation = ToolInvocation::new(target.canonical_name.clone(), request.input);
        self.scope
            .activity
            .send_modify(|activity| activity.active += 1);
        let active = ActiveCall(self.scope.activity.clone());
        if self.scope.closing.is_cancelled() {
            return Ok(text_error("The Agena turn has ended."));
        }
        // The accepted call outlives transport disconnects. The bridge holds
        // the attempt open until this call has committed or been cancelled.
        let cancel = self.scope.closing.child_token();
        let result = tokio::spawn(async move {
            let _guard = guard;
            let _active = active;
            let call = turn.call_tool(invocation, input, &cancel);
            tokio::pin!(call);
            if let Some(request_cancel) = request_cancel {
                tokio::select! {
                    biased;
                    _ = request_cancel.cancelled() => {
                        cancel.cancel();
                        call.await
                    }
                    result = &mut call => result,
                }
            } else {
                call.await
            }
        })
        .await
        .map_err(|error| McpServerError::Backend(error.to_string()))?;
        match result {
            Ok(result) => Ok(result),
            Err(AppError::Cancelled) => Err(McpServerError::Cancelled),
            Err(error) => Ok(text_error(error.public_message())),
        }
    }
}

impl ExternalTurn {
    async fn begin_routed_child_mcp_tool(
        &self,
        child_native_id: &str,
        name: String,
        input: Value,
    ) -> Result<Option<super::transcript::subagents::ChildMcpToolTarget>, AppError> {
        match self
            .begin_child_mcp_tool(child_native_id, name.clone(), input)
            .await
        {
            Ok(target) => Ok(target),
            Err(AppError::Cancelled) => Err(AppError::Cancelled),
            Err(error) => {
                tracing::warn!(
                    subagent_session = child_native_id,
                    tool = %name,
                    error = %error,
                    "failed to mirror MCP tool call onto child session; falling back to root session"
                );
                Ok(None)
            }
        }
    }

    async fn record_protocol_response(
        &self,
        name: String,
        input: Value,
        response: agena_tool_api::ToolApiResponse,
    ) -> Result<(), AppError> {
        if let Some(child_native_id) = self.resolve_subagent_mcp_target(&name, None).await
            && let Some(target) = self
                .begin_routed_child_mcp_tool(&child_native_id, name.clone(), input.clone())
                .await?
        {
            return super::super::tool_api::complete_protocol_response(target.tool, Ok(response))
                .await;
        }
        let tool = self.begin_tool(name, input).await?;
        super::super::tool_api::complete_protocol_response(tool, Ok(response)).await
    }

    pub(super) async fn invoke_tool(
        &self,
        invocation: ToolInvocation,
        input: Value,
        cancel: &CancellationToken,
    ) -> Result<(ToolHandle, ToolResult), AppError> {
        let (_, tool, result) = self
            .invoke_tool_scoped(invocation, input, cancel, false)
            .await?;
        Ok((tool, result))
    }

    async fn invoke_tool_scoped(
        &self,
        invocation: ToolInvocation,
        input: Value,
        cancel: &CancellationToken,
        allow_subagent_routing: bool,
    ) -> Result<(SessionId, ToolHandle, ToolResult), AppError> {
        if cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        let routed_child = if allow_subagent_routing {
            if let Some(child_native_id) = self
                .resolve_subagent_mcp_target("tools_call", Some(&invocation.name))
                .await
            {
                self.begin_routed_child_mcp_tool(
                    &child_native_id,
                    invocation.name.clone(),
                    input.clone(),
                )
                .await?
            } else {
                None
            }
        } else {
            None
        };
        let (target_session, tool, control, is_child) = match routed_child {
            Some(target) => {
                let child_control = self.child_run_control(&target);
                (target.session_id, target.tool, child_control, true)
            }
            None => {
                let tool = self.begin_tool(invocation.name.clone(), input).await?;
                self.control
                    .phase(agena_domain::ExecutionPhase::ExecutingTools);
                (self.control.session, tool, self.control.clone(), false)
            }
        };
        let result = self
            .manager
            .execute_tool(
                tool.clone(),
                invocation.clone(),
                self.executor.clone(),
                control,
                self.control.state.clone(),
                super::super::media::MediaTarget::ExternalAgent(self.agent.clone()),
                Some(cancel.clone()),
            )
            .await?;
        if self.control.cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        if !is_child {
            self.control
                .phase(agena_domain::ExecutionPhase::StreamingModel);
        }
        if result.phase == ToolPhase::Cancelled && cancel.is_cancelled() {
            return Err(AppError::Cancelled);
        }
        Ok((target_session, tool, result))
    }

    async fn call_tool(
        &self,
        invocation: ToolInvocation,
        input: Value,
        cancel: &CancellationToken,
    ) -> Result<CallToolResult, AppError> {
        let (session, tool, result) = self
            .invoke_tool_scoped(invocation, input, cancel, true)
            .await?;
        let reader = &self.manager.kernel().reader;
        let stored = read_with_busy_retry(session, "external_agent_tool", || {
            reader.tool(session, tool.id())
        })
        .await?;
        let mut heads = Vec::with_capacity(stored.outputs.len());
        for output in &stored.outputs {
            heads.push(
                read_with_busy_retry(session, "external_agent_tool_content", || async {
                    reader.watch_content(session, output.id).await?.head()
                })
                .await?,
            );
        }
        let model = self.agent.run_identity();
        let route = format!("acp:{}", self.agent.id());
        let projection = tool_result::Projection {
            reader,
            session,
            target: (&model, Some(&route)),
            executor: Some(&self.executor),
            budget: run_read_budget(),
        };
        let stored_tool = PromptTool {
            id: stored.id,
            execution_kind: stored.execution_kind,
            call: stored.call.clone(),
            phase: result.phase,
            result: Some(result.value),
        };
        let heads = heads.iter().map(|head| &**head).collect::<Vec<_>>();
        let projected = projection
            .result(stored.entry_id, &stored_tool, &heads)
            .await
            .map_err(kernel_error)?;
        let (media_blocks, notices) =
            mcp_media_blocks_for_attachments(&self.agent, projected.attachments);
        let summary = stored_tool
            .result
            .as_ref()
            .and_then(|result| result["summary"].as_str());
        let message = tool_result::external_message(projected.json, notices, summary)
            .map_err(kernel_error)?;
        let mut response = if result.phase == ToolPhase::Succeeded {
            text_result(message)
        } else {
            text_error(&message)
        };
        response.content.extend(media_blocks);
        Ok(response)
    }
}

fn mcp_media_resource_uri(attachment: &CompletionInputAttachment, index: usize) -> String {
    let mut uri = String::from("agena://media/");
    if let Some(sha) = attachment.sha256.as_deref().filter(|s| !s.is_empty()) {
        let short: String = sha.chars().take(16).collect();
        uri.push_str(&short);
        uri.push('/');
    } else {
        uri.push_str(&format!("{index}/"));
    }
    let name = attachment
        .filename
        .as_deref()
        .or(attachment.title.as_deref())
        .unwrap_or("attachment");
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.') {
            uri.push(byte as char);
        } else {
            uri.push_str(&format!("%{byte:02X}"));
        }
    }
    uri
}

fn mcp_media_blocks_for_attachments(
    agent: &ExternalAgent,
    attachments: Vec<CompletionInputAttachment>,
) -> (Vec<ContentBlock>, Vec<String>) {
    let supports_rich_mcp_media = matches!(agent, ExternalAgent::Antigravity);
    let mut blocks = Vec::new();
    let mut notices = Vec::new();
    for (index, attachment) in attachments.into_iter().enumerate() {
        let label = attachment
            .filename
            .clone()
            .or_else(|| attachment.title.clone())
            .unwrap_or_else(|| "Tool attachment".into());
        let uri = mcp_media_resource_uri(&attachment, index);
        match attachment.source {
            CompletionInputAttachmentSource::ProviderData { data, .. }
                if attachment.kind == CompletionInputAttachmentKind::Image
                    && attachment.mime.starts_with("image/") =>
            {
                blocks.push(ContentBlock::Image {
                    data,
                    mime_type: attachment.mime,
                    annotations: None,
                    meta: None,
                });
            }
            CompletionInputAttachmentSource::ProviderData { data, .. }
                if supports_rich_mcp_media
                    && attachment.kind == CompletionInputAttachmentKind::Audio
                    && attachment.mime.starts_with("audio/") =>
            {
                blocks.push(ContentBlock::Audio {
                    data,
                    mime_type: attachment.mime,
                    annotations: None,
                    meta: None,
                });
            }
            CompletionInputAttachmentSource::ProviderData { data, .. }
                if supports_rich_mcp_media =>
            {
                let (text, blob) = if attachment.mime.starts_with("text/")
                    && let Ok(bytes) = STANDARD.decode(&data)
                    && let Ok(decoded) = String::from_utf8(bytes)
                {
                    (Some(decoded), None)
                } else {
                    (None, Some(data))
                };
                blocks.push(ContentBlock::Resource {
                    resource: ResourceContents {
                        uri,
                        mime_type: Some(attachment.mime),
                        text,
                        blob,
                        meta: None,
                    },
                    annotations: None,
                    meta: None,
                });
            }
            CompletionInputAttachmentSource::Unavailable { reason } => {
                notices.push(AttachmentSource::unavailable_notice(&label, &reason));
            }
            _ if attachment.kind == CompletionInputAttachmentKind::Image => {
                notices.push(AttachmentSource::unavailable_notice(
                    &label,
                    "the external agent needs inline image bytes",
                ));
            }
            _ if supports_rich_mcp_media => {
                notices.push(AttachmentSource::unavailable_notice(
                    &label,
                    "the external agent needs inline media bytes",
                ));
            }
            _ => {}
        }
    }
    (blocks, notices)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn persistent_http_allows_idle_protocol_handshake_and_rejects_idle_tool_calls() {
        let server = PersistentHttp::start()
            .await
            .expect("start persistent http");
        let url = server.descriptor["url"].as_str().expect("url").to_owned();
        let auth = server.descriptor["headers"][0]["value"]
            .as_str()
            .expect("auth")
            .to_owned();
        let client = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("reqwest client");

        // Unauthorized request must still be rejected with 401.
        let unauth = client
            .post(&url)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#)
            .send()
            .await
            .expect("unauth request");
        assert_eq!(unauth.status(), StatusCode::UNAUTHORIZED);

        // Authorized initialize while idle (active == None) must NOT return 401.
        let init = client
            .post(&url)
            .header(header::AUTHORIZATION, &auth)
            .header(header::CONTENT_TYPE, "application/json")
            .header(header::ACCEPT, "application/json, text/event-stream")
            .body(r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"test","version":"1.0"}}}"#)
            .send()
            .await
            .expect("init request");
        assert_eq!(init.status(), StatusCode::OK);

        // Direct SwitchableBackend call_tool while detached refuses execution cleanly.
        let backend = SwitchableBackend(server.active.clone());
        let result = backend
            .call_tool(CallToolParams {
                name: "plugins_list".into(),
                arguments: Some(json!({})),
            })
            .await
            .expect("idle call_tool returns error payload");
        assert!(result.is_error);

        server.close().await;
    }

    #[test]
    fn antigravity_mcp_media_maps_image_audio_pdf_video_and_text_resources() {
        let provider_attachment = |kind: CompletionInputAttachmentKind,
                                   mime: &str,
                                   filename: &str,
                                   bytes: &[u8]| CompletionInputAttachment {
            kind,
            mime: mime.into(),
            source: CompletionInputAttachmentSource::ProviderData {
                route: "acp:antigravity".into(),
                data: STANDARD.encode(bytes),
            },
            filename: Some(filename.into()),
            title: None,
            size_bytes: Some(bytes.len() as u64),
            sha256: Some("0123456789abcdef0000".into()),
            width: None,
            height: None,
            duration_ms: None,
            page_count: None,
        };

        let (blocks, notices) = mcp_media_blocks_for_attachments(
            &ExternalAgent::Antigravity,
            vec![
                provider_attachment(
                    CompletionInputAttachmentKind::Image,
                    "image/png",
                    "shot.png",
                    b"png",
                ),
                provider_attachment(
                    CompletionInputAttachmentKind::Audio,
                    "audio/wav",
                    "clip.wav",
                    b"wav",
                ),
                provider_attachment(
                    CompletionInputAttachmentKind::Pdf,
                    "application/pdf",
                    "spec v1.pdf",
                    b"%PDF-1.7",
                ),
                provider_attachment(
                    CompletionInputAttachmentKind::Video,
                    "video/mp4",
                    "demo.mp4",
                    b"mp4",
                ),
                provider_attachment(
                    CompletionInputAttachmentKind::File,
                    "text/plain",
                    "note.txt",
                    b"hello world",
                ),
            ],
        );

        assert!(notices.is_empty(), "{notices:?}");
        assert_eq!(blocks.len(), 5);
        assert!(matches!(
            &blocks[0],
            ContentBlock::Image { mime_type, .. } if mime_type == "image/png"
        ));
        assert!(matches!(
            &blocks[1],
            ContentBlock::Audio { mime_type, .. } if mime_type == "audio/wav"
        ));
        assert!(matches!(
            &blocks[2],
            ContentBlock::Resource { resource, .. }
                if resource.uri == "agena://media/0123456789abcdef/spec%20v1.pdf"
                    && resource.mime_type.as_deref() == Some("application/pdf")
                    && resource.blob.is_some()
                    && resource.text.is_none()
        ));
        assert!(matches!(
            &blocks[3],
            ContentBlock::Resource { resource, .. }
                if resource.mime_type.as_deref() == Some("video/mp4")
                    && resource.blob.is_some()
        ));
        assert!(matches!(
            &blocks[4],
            ContentBlock::Resource { resource, .. }
                if resource.mime_type.as_deref() == Some("text/plain")
                    && resource.text.as_deref() == Some("hello world")
                    && resource.blob.is_none()
        ));

        let (claude_blocks, claude_notices) = mcp_media_blocks_for_attachments(
            &ExternalAgent::Custom("custom-acp".into()),
            vec![
                provider_attachment(
                    CompletionInputAttachmentKind::Image,
                    "image/png",
                    "shot.png",
                    b"png",
                ),
                provider_attachment(
                    CompletionInputAttachmentKind::Audio,
                    "audio/wav",
                    "clip.wav",
                    b"wav",
                ),
            ],
        );
        assert!(claude_notices.is_empty());
        assert_eq!(claude_blocks.len(), 1);
        assert!(matches!(&claude_blocks[0], ContentBlock::Image { .. }));
    }
}
