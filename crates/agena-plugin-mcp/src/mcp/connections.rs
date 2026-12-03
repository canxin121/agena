//! Persistent connection tools share the UI store and retain callback permissions.
#[cfg(test)]
mod tests;
use super::*;
use agena_domain::{PathKind, mcp_connections::*};
use agena_mcp_client::{
    FileTokenStore, HttpAuth, McpError, McpResult, McpToolPolicy, ServerSpec, management,
};
use agena_plugin_host::sdk::{
    HostClient, PluginErrorKind,
    host_api::{
        HostMcpServerSpec, HostPreparedProcessSandbox, HostProcessResources, PermissionQuery,
    },
};
use agena_runtime_config::{
    McpHttpAuthConfig, McpServerConfig,
    mcp_connections::{
        McpConnectionStore, McpManagementError, McpManagementResult, validate_connection,
    },
};
use std::path::{Path, PathBuf};
use std::{collections::BTreeSet, net::SocketAddr, sync::Mutex};

#[derive(Clone, Debug, Default, Serialize, Deserialize, JsonSchema, ToolInput)]
#[serde(deny_unknown_fields)]
pub(super) struct ConnectionListInput {}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, ToolInput)]
#[serde(deny_unknown_fields)]
pub(super) struct ConnectionIdInput {
    /// Opaque ID returned by connections.list or connections.get.
    pub id: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, ToolInput)]
pub(super) struct ConnectionCreateInput {
    #[serde(flatten)]
    pub request: McpConnectionCreateRequest,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, ToolInput)]
pub(super) struct ConnectionUpdateInput {
    pub id: String,
    #[serde(flatten)]
    pub request: McpConnectionUpdateRequest,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, ToolInput)]
#[serde(deny_unknown_fields)]
pub(super) struct ConnectionDeleteInput {
    pub id: String,
    pub expected_revision: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, ToolInput)]
pub(super) struct ConnectionEnabledInput {
    pub id: String,
    #[serde(flatten)]
    pub request: McpConnectionEnabledRequest,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, ToolInput)]
pub(super) struct ConnectionImportPreviewInput {
    #[serde(flatten)]
    pub request: McpImportPreviewRequest,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, ToolInput)]
pub(super) struct ConnectionImportInput {
    #[serde(flatten)]
    pub request: McpImportRequest,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, ToolInput)]
#[serde(deny_unknown_fields)]
pub(super) struct ConnectionCredentialInput {
    pub id: String,
    /// Bearer credential to store. Never returned by this tool.
    pub token: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, ToolInput)]
#[serde(deny_unknown_fields)]
pub(super) struct ConnectionAuthStartInput {
    pub id: String,
    pub redirect_uri: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, ToolInput)]
#[serde(deny_unknown_fields)]
pub(super) struct ConnectionAuthCompleteInput {
    pub id: String,
    pub flow_id: String,
    pub callback_url: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, ToolInput)]
#[serde(deny_unknown_fields)]
pub(super) struct ConnectionAuthCancelInput {
    pub id: String,
    pub flow_id: String,
}
#[derive(Clone, Debug, Serialize, Deserialize, JsonSchema, ToolInput)]
pub(super) struct ConnectionBridgeInput {
    #[serde(flatten)]
    pub request: McpBridgeEnabledRequest,
}

fn store_error(error: McpManagementError) -> PluginError {
    PluginError::invalid_params(error.message)
}
const REMOTE_DIAGNOSTIC_LIMIT: usize = 1024;

pub(super) fn cancelled() -> PluginError {
    PluginError::from_kind(PluginErrorKind::Cancelled, "The MCP request was cancelled.")
}

pub(super) fn transport_error(error: McpError) -> PluginError {
    let kind = match &error {
        McpError::PermissionDenied | McpError::ToolDisallowed { .. } => {
            PluginErrorKind::PolicyDenied
        }
        McpError::SamplingDeclined => PluginErrorKind::UserDeclined,
        McpError::Timeout(_) => PluginErrorKind::Timeout,
        // rmcp's default cancellation is flattened into Transport by the client.
        McpError::Transport(message) if message == "request cancelled" => return cancelled(),
        McpError::Transport(message) if message.contains("MCP HTTP DNS resolution timed out") => {
            return PluginError::from_kind(
                PluginErrorKind::Timeout,
                "MCP HTTP DNS resolution timed out.",
            );
        }
        McpError::Transport(message)
            if message.contains("permission for an MCP network endpoint was not granted") =>
        {
            PluginErrorKind::PolicyDenied
        }
        McpError::Io(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {
            PluginErrorKind::PolicyDenied
        }
        McpError::Io(error) if error.kind() == std::io::ErrorKind::TimedOut => {
            PluginErrorKind::Timeout
        }
        McpError::CapabilityUnavailable { .. } | McpError::SamplingUnsupported => {
            PluginErrorKind::CapabilityUnavailable
        }
        McpError::Auth(_) => PluginErrorKind::InvalidParams,
        McpError::Transport(_)
        | McpError::Http(_)
        | McpError::Io(_)
        | McpError::TransportClosed
        | McpError::ServerNotConnected(_)
        | McpError::Shutdown
        | McpError::UnconfirmedClosure => PluginErrorKind::Disconnected,
        McpError::Rpc { .. } | McpError::Malformed(_) | McpError::Serde(_) => {
            PluginErrorKind::Internal
        }
    };
    let public = match (kind, &error) {
        (PluginErrorKind::PolicyDenied, McpError::Transport(_) | McpError::Io(_)) => {
            McpError::PermissionDenied.user_message()
        }
        (PluginErrorKind::Timeout, McpError::Io(_)) => "The MCP request timed out.".into(),
        _ => error.user_message(),
    };
    match error {
        McpError::Rpc { code, message } => PluginError::from_kind_with_public_detail(
            kind,
            format!(
                "MCP RPC error {code}. {}",
                output::excerpt(&message, REMOTE_DIAGNOSTIC_LIMIT)
            ),
            public,
        ),
        _ => PluginError::from_kind(kind, public),
    }
}

pub(super) fn tool_rejection(content: &[ContentBlock]) -> PluginError {
    let mut diagnostic = String::new();
    for block in content {
        if diagnostic.len() >= REMOTE_DIAGNOSTIC_LIMIT {
            break;
        }
        if let ContentBlock::Text { text, .. } = block {
            if !diagnostic.is_empty() {
                diagnostic.push('\n');
            }
            output::push_excerpt(&mut diagnostic, text, REMOTE_DIAGNOSTIC_LIMIT);
        }
    }
    let detail = agena_failure::diagnostic::scrubbed_preserve(&diagnostic, 180);
    let mut public = "The MCP server reported a tool error.".to_owned();
    if !detail.is_empty() {
        public.push(' ');
        public.push_str(&detail);
    }
    // InvalidParams is the host's non-internal request failure kind. Keep the
    // protocol-level rejection distinct on the plugin's typed error as well.
    let mut error = PluginError::invalid_params_with_public_detail(diagnostic, public);
    error.failure.code = agena_failure::FailureCode::new("mcp.tool_rejected");
    error
}
async fn io<T: Send + 'static>(
    f: impl FnOnce() -> McpManagementResult<T> + Send + 'static,
) -> SdkResult<T> {
    tokio::task::spawn_blocking(f)
        .await
        .map_err(|_| PluginError::internal("MCP configuration operation could not finish."))?
        .map_err(store_error)
}
fn output<T: Serialize>(
    label: &str,
    summary: impl Into<String>,
    text: impl Into<String>,
    value: T,
) -> SdkResult<ToolInvokeOutput> {
    let value = serde_json::to_value(value)
        .map_err(|_| PluginError::internal("Could not encode MCP management result."))?;
    Ok(ToolInvokeOutput::from_parts(
        label,
        summary,
        text,
        Some(value),
        BTreeMap::new(),
        vec![],
    ))
}

fn connection_detail_output(
    label: &str,
    detail: McpConnectionDetail,
) -> SdkResult<ToolInvokeOutput> {
    let summary = &detail.summary;
    let name = output::excerpt(&summary.name, 128);
    let scope = match summary.scope {
        McpConnectionScope::Global => "global",
        McpConnectionScope::Workspace => "workspace",
    };
    let text = format!(
        "{name} uses {} in the {scope} scope. {} tools advertised.",
        summary.transport, summary.tool_count,
    );
    output(label, format!("{name} · {}", summary.state), text, detail)
}

pub fn network_permission_target(target: &str) -> SdkResult<String> {
    let url = url::Url::parse(target)
        .map_err(|_| PluginError::invalid_params("MCP endpoint must be a valid HTTP(S) URL"))?;
    if !matches!(url.scheme(), "http" | "https")
        || url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(PluginError::invalid_params(
            "MCP endpoint must be HTTP(S) without embedded credentials",
        ));
    }
    Ok(url.origin().ascii_serialization())
}

pub struct ConnectionNetworkAuthority {
    host: Arc<dyn HostClient>,
    context: agena_plugin_host::sdk::host_api::HostCallbackContext,
    cancellation: Option<agena_process::sandbox_http::WorkerCancellation>,
    denial: Mutex<Option<PluginError>>,
    catalog_grant: Mutex<Option<CatalogGrant>>,
}

#[derive(Clone)]
pub(super) struct CatalogGrant {
    origin: String,
    addresses: BTreeSet<SocketAddr>,
    policy: Option<[u8; 32]>,
}
#[async_trait::async_trait]
impl agena_mcp_client::McpHttpNetworkAuthorizer for ConnectionNetworkAuthority {
    fn cancellation(&self) -> Option<agena_process::sandbox_http::WorkerCancellation> {
        self.cancellation.as_ref().map(|token| token.child_token())
    }

    async fn authorize(&self, target: &str) -> agena_mcp_client::McpResult<()> {
        let target = network_permission_target(target)
            .map_err(|_| agena_mcp_client::McpError::PermissionDenied)?;
        self.record_catalog_grant(&target, |_| true);
        if let Err(error) = agena_plugin_host::sdk::host_api::run_in_isolated_host_callback_context(
            self.context.clone(),
            self.host.require_network_permission(target),
        )
        .await
        {
            if let Ok(mut denial) = self.denial.lock() {
                *denial = Some(error);
            }
            return Err(agena_mcp_client::McpError::PermissionDenied);
        }
        Ok(())
    }

    async fn sandbox_policy(
        &self,
        target: &str,
    ) -> agena_mcp_client::McpResult<agena_process::sandbox::SandboxPolicy> {
        let target = network_permission_target(target)
            .map_err(|_| agena_mcp_client::McpError::PermissionDenied)?;
        match self.prepare_worker(&target).await {
            Ok(prepared) => {
                self.record_catalog_grant(&target, |grant| {
                    let Some(policy) = policy_revision(&prepared) else {
                        return false;
                    };
                    if grant.policy.is_some_and(|prior| prior != policy) {
                        return false;
                    }
                    grant.policy = Some(policy);
                    true
                });
                serde_json::from_value(prepared.policy).map_err(|_| McpError::PermissionDenied)
            }
            Err(error) => {
                if let Ok(mut denial) = self.denial.lock() {
                    *denial = Some(error);
                }
                Err(agena_mcp_client::McpError::PermissionDenied)
            }
        }
    }

    async fn authorize_resolved(
        &self,
        target: &str,
        address: SocketAddr,
    ) -> agena_mcp_client::McpResult<bool> {
        let target = network_permission_target(target)
            .map_err(|_| agena_mcp_client::McpError::PermissionDenied)?;
        let result = agena_plugin_host::sdk::host_api::run_in_isolated_host_callback_context(
            self.context.clone(),
            self.host
                .check_resolved_network_permission(target.clone(), address.to_string()),
        )
        .await;
        match result {
            Ok(PermissionQuery::Allow {}) => {
                self.record_catalog_grant(&target, |grant| {
                    grant.addresses.insert(address);
                    grant.addresses.len() <= 32
                });
                Ok(true)
            }
            Ok(_) => Ok(false),
            Err(error) => {
                if let Ok(mut denial) = self.denial.lock() {
                    *denial = Some(error);
                }
                Err(agena_mcp_client::McpError::PermissionDenied)
            }
        }
    }
}
impl ConnectionNetworkAuthority {
    pub fn current(host: Arc<dyn HostClient>) -> SdkResult<Arc<Self>> {
        Ok(Arc::new(Self {
            host,
            context: agena_plugin_host::sdk::host_api::current_host_callback_context().ok_or_else(
                || PluginError::internal("MCP HTTP requires an active host callback context"),
            )?,
            cancellation: agena_plugin_host::current_plugin_call_completion()
                .map(|completion| completion.cancellation_token()),
            denial: Default::default(),
            catalog_grant: Default::default(),
        }))
    }

    pub fn finish<T>(&self, result: McpResult<T>) -> SdkResult<T> {
        let denial = self.denial.lock().ok().and_then(|mut denial| denial.take());
        if result.is_err()
            && self
                .cancellation
                .as_ref()
                .is_some_and(CancellationToken::is_cancelled)
        {
            return Err(cancelled());
        }
        if let Some(error) = denial {
            return Err(error);
        }
        result.map_err(transport_error)
    }

    async fn prepare_worker(&self, origin: &str) -> SdkResult<HostPreparedProcessSandbox> {
        agena_plugin_host::sdk::host_api::run_in_isolated_host_callback_context(
            self.context.clone(),
            self.host.prepare_worker_sandbox(HostProcessResources {
                network: vec![origin.to_owned()],
                ..Default::default()
            }),
        )
        .await
    }

    pub(super) async fn policy_revision(&self, origin: &str) -> SdkResult<Option<[u8; 32]>> {
        Ok(policy_revision(&self.prepare_worker(origin).await?))
    }

    pub(super) fn track_catalog(&self, origin: String) {
        *self.catalog_grant.lock().unwrap_or_else(|e| e.into_inner()) = Some(CatalogGrant {
            origin,
            addresses: BTreeSet::new(),
            policy: None,
        });
    }

    fn record_catalog_grant(&self, origin: &str, update: impl FnOnce(&mut CatalogGrant) -> bool) {
        let mut grant = self.catalog_grant.lock().unwrap_or_else(|e| e.into_inner());
        let Some(state) = grant.as_mut() else {
            return;
        };
        if state.origin != origin || !update(state) {
            *grant = None;
        }
    }

    pub(super) fn catalog_grant(&self) -> Option<CatalogGrant> {
        self.catalog_grant
            .lock()
            .ok()?
            .take()
            .filter(|grant| grant.policy.is_some() && !grant.addresses.is_empty())
    }

    pub(super) async fn allows_cached_catalog(&self, grant: &CatalogGrant) -> SdkResult<bool> {
        if self.policy_revision(&grant.origin).await? != grant.policy {
            return Ok(false);
        }
        for address in &grant.addresses {
            let result = agena_mcp_client::McpHttpNetworkAuthorizer::authorize_resolved(
                self,
                &grant.origin,
                *address,
            )
            .await;
            if !self.finish(result)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

pub(super) fn policy_revision(prepared: &HostPreparedProcessSandbox) -> Option<[u8; 32]> {
    if prepared.call_bound {
        return None;
    }
    output::json_digest(&(
        &prepared.scope,
        &prepared.workspace_root,
        &prepared.cwd,
        &prepared.additional_working_directories,
        &prepared.policy,
        prepared.permission_snapshot.as_ref()?,
    ))
    .ok()
}

impl McpPlugin {
    fn connection_host(&self) -> SdkResult<&Arc<dyn HostClient>> {
        self.host
            .get()
            .ok_or_else(|| PluginError::internal("MCP plugin invoked before initialization."))
    }

    async fn connection_store_metadata(&self) -> SdkResult<McpConnectionStore> {
        let host = self.connection_host()?;
        let meta = host.read_config(Some("meta".into())).await?;
        let path = |key: &str| -> SdkResult<PathBuf> {
            meta.get(key)
                .and_then(Value::as_str)
                .map(PathBuf::from)
                .ok_or_else(|| PluginError::internal("MCP configuration paths are unavailable."))
        };
        let global = path("config_path")?;
        let workspace = path("project_config_path")?;
        let root = workspace
            .parent()
            .and_then(Path::parent)
            .ok_or_else(|| PluginError::internal("MCP workspace path is unavailable."))?
            .to_path_buf();
        let active = host
            .read_config(Some("config.plugins.list.\"agena.mcp\".settings".into()))
            .await?;
        Ok(McpConnectionStore::new(global, workspace, root).with_active_settings(active))
    }

    async fn connection_catalog_store(&self) -> SdkResult<McpConnectionStore> {
        let store = self.connection_store_metadata().await?;
        let host = self.connection_host()?.as_ref();
        host.require_mcp_global_config_read().await?;
        agena_plugin_support::permissions::require_path(
            host,
            PathKind::Read,
            &store.workspace_path.to_string_lossy(),
        )
        .await?;
        Ok(store)
    }

    async fn connection_store(
        &self,
        write: Option<McpConnectionScope>,
    ) -> SdkResult<McpConnectionStore> {
        let store = self.connection_store_metadata().await?;
        let host = self.connection_host()?.as_ref();
        for path in [&store.global_path, &store.workspace_path] {
            agena_plugin_support::permissions::require_path(
                host,
                PathKind::Read,
                &path.to_string_lossy(),
            )
            .await?;
        }
        if let Some(scope) = write {
            let path = if scope == McpConnectionScope::Global {
                &store.global_path
            } else {
                &store.workspace_path
            };
            agena_plugin_support::permissions::require_path(
                host,
                PathKind::Write,
                &path.to_string_lossy(),
            )
            .await?;
        }
        Ok(store)
    }

    async fn writable_connection_store(&self, id: &str) -> SdkResult<McpConnectionStore> {
        let store = self.connection_store(None).await?;
        let target = id.to_owned();
        let scope = io(move || store.raw(&target).map(|(scope, _, _)| scope)).await?;
        self.connection_store(Some(scope)).await
    }

    pub(super) fn connection_network_authority(
        &self,
    ) -> SdkResult<Arc<ConnectionNetworkAuthority>> {
        ConnectionNetworkAuthority::current(Arc::clone(self.connection_host()?))
    }

    async fn connection_secret_access(&self) -> SdkResult<()> {
        let path = agena_storage_layout::StorageLayout::current().secrets_dir();
        for kind in [PathKind::Read, PathKind::Write] {
            agena_plugin_support::permissions::require_path(
                self.connection_host()?.as_ref(),
                kind,
                &path.to_string_lossy(),
            )
            .await?;
        }
        Ok(())
    }

    async fn authorize_connection(
        &self,
        store: &McpConnectionStore,
        name: &str,
        config: &McpServerConfig,
    ) -> SdkResult<ServerSpec> {
        let spec = connection_spec(config, &store.workspace_root)?;
        let authority = match &spec {
            ServerSpec::Stdio {
                command,
                args,
                env,
                cwd,
                ..
            } => HostMcpServerSpec::Stdio {
                command: command.clone(),
                args: args.clone(),
                env: env
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect(),
                cwd: cwd.as_ref().map(|p| p.to_string_lossy().into_owned()),
            },
            ServerSpec::Http { url, .. } => HostMcpServerSpec::Http {
                url: network_permission_target(url.as_str())?,
                bearer: None,
                headers: BTreeMap::new(),
            },
        };
        self.connection_host()?
            .require_mcp_server_permission(authority)
            .await?;
        if matches!(
            config,
            McpServerConfig::Http {
                auth: Some(McpHttpAuthConfig::BearerFromStore | McpHttpAuthConfig::OAuth { .. }),
                ..
            }
        ) {
            self.connection_secret_access().await?;
        }
        config.validate(name).map_err(PluginError::invalid_params)?;
        Ok(spec)
    }

    async fn authorize_saved_connection(
        &self,
        store: &McpConnectionStore,
        scope: McpConnectionScope,
        name: &str,
        config: &McpServerConfig,
    ) -> SdkResult<()> {
        if !config.enabled() {
            return Ok(());
        }
        let cloned = store.clone();
        let catalog = io(move || cloned.list()).await?;
        if scope == McpConnectionScope::Global
            && catalog
                .connections
                .iter()
                .any(|c| c.scope == McpConnectionScope::Workspace && c.name == name)
        {
            return Ok(());
        }
        // Saving a configuration grants no process/network permission implicitly.
        self.authorize_connection(store, name, config).await?;
        Ok(())
    }

    async fn connection_saved(
        &self,
        store: McpConnectionStore,
        id: Option<String>,
    ) -> SdkResult<ToolInvokeOutput> {
        let (reload_task_id, warning) = match self.connection_host()?.request_config_reload().await {
            Ok(task) => (Some(task.task_id), Some("Configuration saved. Runtime reload is queued after this tool call; activation is not yet confirmed.".into())),
            Err(_) => (None, Some("Configuration saved, but reload could not be queued. Reload from Diagnostics before using the new settings.".into())),
        };
        let connection = if let Some(id) = id {
            Some(io(move || store.get(&id)).await?)
        } else {
            None
        };
        output(
            "MCP connection saved",
            connection.as_ref().map_or_else(
                || "Settings saved".into(),
                |entry| format!("Saved {}", output::excerpt(&entry.summary.name, 128)),
            ),
            warning.as_deref().unwrap_or_default(),
            McpMutationResult {
                saved: true,
                connection,
                warning: warning.clone(),
                reload_task_id,
            },
        )
    }

    pub(super) async fn connection_list(&self) -> SdkResult<ToolInvokeOutput> {
        let store = self.connection_catalog_store().await?;
        let mut catalog = io(move || store.list()).await?;
        management::project_catalog(&mut catalog, Some(&self.manager)).await;
        let count = catalog.connections.len();
        let connected = catalog
            .connections
            .iter()
            .filter(|item| item.state == "connected")
            .count();
        let mut text = catalog
            .connections
            .iter()
            .take(12)
            .map(|item| format!("- {} ({})", output::excerpt(&item.name, 128), item.state))
            .collect::<Vec<_>>()
            .join("\n");
        if count > 12 {
            text.push_str(&format!("\n{} more connections in the result.", count - 12));
        }
        if count == 0 {
            text = "No saved connections.".into();
        }
        output(
            "MCP connections",
            format!("{count} saved · {connected} connected"),
            text,
            catalog,
        )
    }
    pub(super) async fn connection_get(&self, id: &str) -> SdkResult<ToolInvokeOutput> {
        let store = self.connection_catalog_store().await?;
        let mut detail = self.projected_connection_detail(store, id).await?;
        if detail.summary.state == "invalid" {
            detail.config = Value::Null;
            detail.secret_paths.clear();
        }
        connection_detail_output("MCP connection", detail)
    }

    async fn connection_detail(&self, id: &str) -> SdkResult<McpConnectionDetail> {
        let store = self.connection_store(None).await?;
        self.projected_connection_detail(store, id).await
    }

    async fn projected_connection_detail(
        &self,
        store: McpConnectionStore,
        id: &str,
    ) -> SdkResult<McpConnectionDetail> {
        let id = id.to_owned();
        let mut detail = io(move || store.get(&id)).await?;
        management::project_detail(&mut detail, Some(&self.manager)).await;
        Ok(detail)
    }
    pub(super) async fn connection_create(
        &self,
        input: McpConnectionCreateRequest,
    ) -> SdkResult<ToolInvokeOutput> {
        let store = self.connection_store(Some(input.scope)).await?;
        let config =
            validate_connection(input.name.trim(), input.config.clone()).map_err(store_error)?;
        self.authorize_saved_connection(&store, input.scope, input.name.trim(), &config)
            .await?;
        let cloned = store.clone();
        let id = io(move || cloned.create(input)).await?;
        self.connection_saved(store, Some(id)).await
    }
    pub(super) async fn connection_update(
        &self,
        id: String,
        input: McpConnectionUpdateRequest,
    ) -> SdkResult<ToolInvokeOutput> {
        let store = self.writable_connection_store(&id).await?;
        let cloned = store.clone();
        let target = id.clone();
        let prepared = input.clone();
        let (scope, name, config) = io(move || cloned.prepare_update(&target, &prepared)).await?;
        self.authorize_saved_connection(&store, scope, &name, &config)
            .await?;
        let cloned = store.clone();
        let target = id.clone();
        io(move || cloned.update(&target, input)).await?;
        self.connection_saved(store, Some(id)).await
    }
    pub(super) async fn connection_delete(
        &self,
        id: String,
        revision: String,
    ) -> SdkResult<ToolInvokeOutput> {
        let store = self.writable_connection_store(&id).await?;
        let cloned = store.clone();
        let target = id.clone();
        let (scope, name, _) = io(move || cloned.raw(&target)).await?;
        if scope == McpConnectionScope::Workspace {
            let cloned = store.clone();
            let fallback_id = agena_runtime_config::mcp_connections::connection_id(
                McpConnectionScope::Global,
                &name,
            );
            let fallback = io(move || Ok(cloned.raw(&fallback_id).ok())).await?;
            if let Some((_, name, raw)) = fallback
                && let Ok(config) = validate_connection(&name, raw)
                && config.enabled()
            {
                self.authorize_connection(&store, &name, &config).await?;
            }
        }
        let cloned = store.clone();
        io(move || cloned.remove(&id, &revision)).await?;
        self.connection_saved(store, None).await
    }
    pub(super) async fn connection_set_enabled(
        &self,
        id: String,
        input: McpConnectionEnabledRequest,
    ) -> SdkResult<ToolInvokeOutput> {
        let store = self.writable_connection_store(&id).await?;
        let cloned = store.clone();
        let target = id.clone();
        let (scope, name, raw) = io(move || cloned.raw(&target)).await?;
        let mut config = validate_connection(&name, raw).map_err(store_error)?;
        config.set_enabled(input.enabled);
        self.authorize_saved_connection(&store, scope, &name, &config)
            .await?;
        let cloned = store.clone();
        let target = id.clone();
        io(move || cloned.set_enabled(&target, input)).await?;
        self.connection_saved(store, Some(id)).await
    }
    pub(super) async fn connection_import_preview(
        &self,
        input: McpImportPreviewRequest,
    ) -> SdkResult<ToolInvokeOutput> {
        let store = self.connection_store(None).await?;
        let preview = io(move || store.preview_import(&input)).await?;
        let valid = preview.candidates.iter().filter(|item| item.valid).count();
        let conflicts = preview
            .candidates
            .iter()
            .filter(|item| item.conflict)
            .count();
        output(
            "MCP import preview",
            format!(
                "{valid} of {} candidates are valid",
                preview.candidates.len()
            ),
            format!(
                "{conflicts} name conflicts and {} document errors.",
                preview.errors.len()
            ),
            preview,
        )
    }
    pub(super) async fn connection_import(
        &self,
        input: McpImportRequest,
    ) -> SdkResult<ToolInvokeOutput> {
        let store = self.connection_store(Some(input.scope)).await?;
        let cloned = store.clone();
        let prepared = input.clone();
        let connections = io(move || cloned.prepare_import(&prepared)).await?;
        for (name, config) in connections {
            self.authorize_saved_connection(&store, input.scope, &name, &config)
                .await?;
        }
        let cloned = store.clone();
        let ids = io(move || cloned.import(input)).await?;
        let (reload_task_id, warning) = match self.connection_host()?.request_config_reload().await
        {
            Ok(task) => (
                Some(task.task_id),
                Some("Import saved. Runtime reload is queued after this tool call.".into()),
            ),
            Err(_) => (
                None,
                Some("Import saved, but runtime reload could not be queued.".into()),
            ),
        };
        let catalog = io(move || store.list()).await?;
        let installed = catalog
            .connections
            .into_iter()
            .filter(|c| ids.contains(&c.id))
            .collect::<Vec<_>>();
        output(
            "MCP connections imported",
            format!("{} connections installed", installed.len()),
            warning.as_deref().unwrap_or_default(),
            McpImportResult {
                installed,
                warning: warning.clone(),
                reload_task_id,
            },
        )
    }
    async fn configured_connection(
        &self,
        id: &str,
    ) -> SdkResult<(McpConnectionStore, String, McpServerConfig)> {
        let store = self.connection_store(None).await?;
        let cloned = store.clone();
        let target = id.to_owned();
        let (name, config) = io(move || {
            let (_, name, raw) = cloned.raw(&target)?;
            Ok((name.clone(), validate_connection(&name, raw)?))
        })
        .await?;
        Ok((store, name, config))
    }
    pub(super) async fn connection_test(&self, id: &str) -> SdkResult<ToolInvokeOutput> {
        let (store, name, config) = self.configured_connection(id).await?;
        let spec = self.authorize_connection(&store, &name, &config).await?;
        let spec = self.prepare_probe_spec(spec).await?;
        let cloned = store.clone();
        let token_store_enabled = io(move || cloned.token_store_enabled()).await?;
        let timeout = config.timeouts();
        let result = management::test_connection_authorized(
            &name,
            spec,
            store.workspace_root,
            timeout.connect_ms,
            timeout.request_ms,
            token_store_enabled,
            self.connection_network_authority()?,
        )
        .await;
        let text = result.error.clone().unwrap_or_else(|| {
            format!(
                "The server advertised {} tools in {} ms.",
                result.tool_count, result.elapsed_ms
            )
        });
        output(
            "MCP connection test",
            if result.ok {
                "Server responded"
            } else {
                "Connection failed"
            },
            text,
            result,
        )
    }
    pub(super) async fn connection_reconnect(&self, id: &str) -> SdkResult<ToolInvokeOutput> {
        let store = self.connection_catalog_store().await?;
        let catalog = store.clone();
        let target = id.to_owned();
        let (mut detail, config) = io(move || {
            let (detail, config) = catalog.snapshot(&target)?;
            if !detail.summary.effective
                || !detail.summary.enabled
                || matches!(
                    detail.summary.state.as_str(),
                    "pending_reload" | "bridge_disabled"
                )
            {
                return Err(McpManagementError::invalid(
                    "Enable and reload the effective connection before using it.",
                ));
            }
            let config = validate_connection(&detail.summary.name, config)?;
            Ok((detail, config))
        })
        .await?;
        let name = detail.summary.name.clone();
        self.authorize_connection(&store, &name, &config).await?;
        let connection = self.authorized_server_manager(&name, true).await?;
        management::project_detail(&mut detail, Some(&connection.manager)).await;
        connection_detail_output("MCP scoped reconnect", detail)
    }
    pub(super) async fn connection_credential(
        &self,
        id: &str,
        token: Option<String>,
    ) -> SdkResult<ToolInvokeOutput> {
        let (store, name, config) = self.configured_connection(id).await?;
        let McpServerConfig::Http {
            endpoint,
            auth: Some(McpHttpAuthConfig::BearerFromStore),
            ..
        } = &config
        else {
            return Err(PluginError::invalid_params(
                "Select stored bearer authentication before editing the credential.",
            ));
        };
        if token.as_ref().is_some_and(|t| t.trim().is_empty()) {
            return Err(PluginError::invalid_params(
                "Bearer token must not be empty.",
            ));
        }
        self.authorize_connection(&store, &name, &config).await?;
        let endpoint = url::Url::parse(&endpoint.url)
            .map_err(|_| PluginError::invalid_params("Invalid HTTP endpoint."))?;
        let key = agena_mcp_client::credential_store_name(&name, &endpoint);
        io(move || {
            let store = FileTokenStore::new();
            match token {
                Some(token) => store.put_bearer(&key, &token),
                None => store.delete(&key),
            }
            .map_err(|_| McpManagementError::internal("Could not update the stored credential."))
        })
        .await?;
        let detail = self.connection_detail(id).await?;
        if detail.summary.effective
            && detail.summary.enabled
            && !matches!(
                detail.summary.state.as_str(),
                "pending_reload" | "bridge_disabled" | "invalid"
            )
        {
            let _ = self.manager.reconnect(&name).await;
        }
        self.connection_get(id).await
    }
    pub(super) async fn connection_auth_start(
        &self,
        input: &ConnectionAuthStartInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let store = self.connection_store(None).await?;
        let cloned = store.clone();
        let id = input.id.clone();
        let (detail, raw) = io(move || cloned.snapshot(&id)).await?;
        let name = detail.summary.name.clone();
        let config = validate_connection(&name, raw).map_err(store_error)?;
        self.authorize_connection(&store, &name, &config).await?;
        let McpServerConfig::Http {
            endpoint,
            auth:
                Some(McpHttpAuthConfig::OAuth {
                    scopes,
                    client_id,
                    client_secret,
                    client_metadata_url,
                }),
            ..
        } = config
        else {
            return Err(PluginError::invalid_params(
                "Select OAuth authentication before signing in.",
            ));
        };
        let endpoint = url::Url::parse(&endpoint.url)
            .map_err(|_| PluginError::invalid_params("Invalid HTTP endpoint."))?;
        let binding = format!("{}:{}", detail.summary.id, detail.summary.revision);
        let authority = self.connection_network_authority()?;
        let result = self
            .manager
            .oauth_sessions()
            .begin_authorized(
                &name,
                endpoint,
                scopes,
                &input.redirect_uri,
                binding,
                agena_mcp_client::McpOAuthRegistration {
                    client_id,
                    client_secret,
                    client_metadata_url,
                },
                authority.clone(),
            )
            .await;
        let start = authority.finish(result)?;
        let text = format!(
            "Open the authorization URL by {} to sign in.",
            start.expires_at
        );
        output("MCP sign-in URL", "Authorization is ready", text, start)
    }
    pub(super) async fn connection_auth_complete(
        &self,
        input: &ConnectionAuthCompleteInput,
    ) -> SdkResult<ToolInvokeOutput> {
        let (store, name, config) = self.configured_connection(&input.id).await?;
        self.authorize_connection(&store, &name, &config).await?;
        let detail = self.connection_detail(&input.id).await?;
        let authority = self.connection_network_authority()?;
        let result = self
            .manager
            .oauth_sessions()
            .complete_authorized(
                &input.flow_id,
                &input.callback_url,
                &format!("{}:{}", detail.summary.id, detail.summary.revision),
                authority.clone(),
            )
            .await;
        authority.finish(result)?;
        if detail.summary.effective
            && detail.summary.enabled
            && !matches!(
                detail.summary.state.as_str(),
                "pending_reload" | "bridge_disabled" | "invalid"
            )
        {
            let _ = self.manager.reconnect(&name).await;
        }
        self.connection_get(&input.id).await
    }
    pub(super) async fn connection_auth_clear(
        &self,
        id: &str,
        flow: Option<&str>,
    ) -> SdkResult<ToolInvokeOutput> {
        let (store, name, config) = self.configured_connection(id).await?;
        let detail = self.connection_detail(id).await?;
        if let Some(flow) = flow {
            self.manager
                .oauth_sessions()
                .cancel_checked(
                    flow,
                    &format!("{}:{}", detail.summary.id, detail.summary.revision),
                )
                .await
                .map_err(transport_error)?;
        } else {
            self.authorize_connection(&store, &name, &config).await?;
            self.connection_secret_access().await?;
            let McpServerConfig::Http { endpoint, .. } = config else {
                return Err(PluginError::invalid_params(
                    "OAuth is available for HTTP connections.",
                ));
            };
            let endpoint = url::Url::parse(&endpoint.url)
                .map_err(|_| PluginError::invalid_params("Invalid HTTP endpoint."))?;
            self.manager
                .oauth_sessions()
                .logout(&name, &endpoint)
                .await
                .map_err(transport_error)?;
            if detail.summary.effective
                && detail.summary.enabled
                && !matches!(
                    detail.summary.state.as_str(),
                    "pending_reload" | "bridge_disabled" | "invalid"
                )
            {
                let _ = self.manager.reconnect(&name).await;
            }
        }
        self.connection_get(id).await
    }
    pub(super) async fn connection_bridge(
        &self,
        input: McpBridgeEnabledRequest,
    ) -> SdkResult<ToolInvokeOutput> {
        let store = self.connection_store(Some(input.scope)).await?;
        if input.enabled {
            let cloned = store.clone();
            let catalog = io(move || cloned.list()).await?;
            for entry in catalog
                .connections
                .into_iter()
                .filter(|c| c.enabled && c.effective)
            {
                let (store, name, config) = self.configured_connection(&entry.id).await?;
                self.authorize_connection(&store, &name, &config).await?;
            }
        }
        let cloned = store.clone();
        io(move || cloned.set_bridge_enabled(input)).await?;
        self.connection_saved(store, None).await
    }
}

fn connection_spec(config: &McpServerConfig, root: &Path) -> SdkResult<ServerSpec> {
    Ok(match config {
        McpServerConfig::Stdio { process, tools, .. } => ServerSpec::Stdio {
            command: process.command.clone(),
            args: process.args.clone(),
            env: process
                .env
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            cwd: Some(match &process.cwd {
                Some(cwd) if cwd.is_absolute() => cwd.clone(),
                Some(cwd) => root.join(cwd),
                None => root.into(),
            }),
            tool_policy: McpToolPolicy::Patterns {
                include: tools.include.clone(),
                exclude: tools.exclude.clone(),
            },
            resources: agena_mcp_client::StdioResourceDeclarations {
                reads: process.reads.clone(),
                writes: process.writes.clone(),
                network: process.network.clone(),
            },
            sandbox: None,
        },
        McpServerConfig::Http {
            endpoint,
            auth,
            tools,
            ..
        } => ServerSpec::Http {
            transport: Default::default(),
            url: url::Url::parse(&endpoint.url)
                .map_err(|_| PluginError::invalid_params("Invalid HTTP endpoint."))?,
            headers: endpoint
                .headers
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect(),
            auth: auth.as_ref().map(|auth| match auth {
                McpHttpAuthConfig::Bearer { token } => HttpAuth::Bearer(token.clone()),
                McpHttpAuthConfig::BearerFromEnv { env } => HttpAuth::BearerFromEnv(env.clone()),
                McpHttpAuthConfig::BearerFromStore => HttpAuth::BearerFromStore,
                McpHttpAuthConfig::OAuth {
                    scopes,
                    client_id,
                    client_secret,
                    client_metadata_url,
                } => HttpAuth::OAuth {
                    scopes: scopes.clone(),
                    registration: agena_mcp_client::McpOAuthRegistration {
                        client_id: client_id.clone(),
                        client_secret: client_secret.clone(),
                        client_metadata_url: client_metadata_url.clone(),
                    },
                },
                McpHttpAuthConfig::Custom { headers } => HttpAuth::Custom(
                    headers
                        .iter()
                        .map(|(k, v)| (k.clone(), v.clone()))
                        .collect(),
                ),
            }),
            tool_policy: McpToolPolicy::Patterns {
                include: tools.include.clone(),
                exclude: tools.exclude.clone(),
            },
        },
    })
}
