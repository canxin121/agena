use super::catalog::{
    CACHEABLE_CATALOG_BYTES, CATALOG_TTL, DescriptorCatalog, DiscoveryScope, DiscoverySnapshot,
    credential_revision,
};
use super::*;
use agena_mcp_client::{McpHttpNetworkAuthorizer, McpResult, McpSandboxContext, ServerSpec};
use agena_plugin_host::sdk::host_api::{
    HostPreparedProcessSandbox, HostProcessResources, current_host_callback_context,
};
use std::{
    future::Future,
    path::{Path, PathBuf},
    sync::Mutex,
};
use tokio::time::Instant;

pub(super) struct AuthorizedServer {
    pub manager: Arc<McpConnectionManager>,
    pub network: Option<Arc<ConnectionNetworkAuthority>>,
}

impl AuthorizedServer {
    pub fn finish<T>(&self, result: McpResult<T>) -> SdkResult<T> {
        match &self.network {
            Some(network) => network.finish(result),
            None => result.map_err(transport_error),
        }
    }

    pub async fn request<T>(&self, request: impl Future<Output = McpResult<T>>) -> SdkResult<T> {
        self.finish(request.await)
    }

    pub async fn request_until_cancelled<T>(
        &self,
        cancellation: &CancellationToken,
        request: impl Future<Output = McpResult<T>>,
    ) -> SdkResult<T> {
        tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(cancelled()),
            result = request => self.finish(result),
        }
    }
}

pub async fn prepare_stdio_sandbox(
    host: &dyn agena_plugin_host::sdk::HostClient,
    spec: &ServerSpec,
) -> SdkResult<Option<HostPreparedProcessSandbox>> {
    let ServerSpec::Stdio { cwd, resources, .. } = spec else {
        return Ok(None);
    };
    host.prepare_process_sandbox(HostProcessResources {
        cwd: cwd.as_ref().map(|path| path.to_string_lossy().into_owned()),
        reads: resources.reads.clone(),
        writes: resources.writes.clone(),
        network: resources.network.clone(),
    })
    .await
    .map(Some)
}

impl McpPlugin {
    pub(super) async fn prepare_stdio_sandbox(
        &self,
        spec: &ServerSpec,
    ) -> SdkResult<Option<HostPreparedProcessSandbox>> {
        let host = self
            .host
            .get()
            .ok_or_else(|| PluginError::internal("MCP permission host is not initialized"))?;
        prepare_stdio_sandbox(host.as_ref(), spec).await
    }

    pub(super) async fn authorize_server(&self, server: &str) -> SdkResult<AuthorizedServer> {
        self.authorized_server_manager(server, false).await
    }

    pub(super) async fn authorized_server_manager(
        &self,
        server: &str,
        reconnect: bool,
    ) -> SdkResult<AuthorizedServer> {
        let callback = current_host_callback_context();
        let workspace = callback
            .as_ref()
            .and_then(|context| context.workspace_root.as_deref())
            .map(Path::new);
        let spec = self.scoped_server_spec(server, workspace).await?;
        if let ServerSpec::Http { url, .. } = &spec {
            let authority = self.authorize_http_origin(url).await?;
            return self
                .open_scoped_http(server, workspace, authority, self.session_roots().await?)
                .await;
        }
        self.open_scoped_stdio(server, &spec, reconnect).await
    }

    async fn scoped_server_spec(
        &self,
        server: &str,
        workspace: Option<&Path>,
    ) -> SdkResult<ServerSpec> {
        match workspace {
            Some(workspace) => {
                self.manager
                    .server_spec_in_workspace(server, workspace)
                    .await
            }
            None => self.manager.server_spec(server).await,
        }
        .map_err(transport_error)
    }

    async fn authorize_http_origin(
        &self,
        url: &url::Url,
    ) -> SdkResult<Arc<ConnectionNetworkAuthority>> {
        let authority = self.connection_network_authority()?;
        let target = network_permission_target(url.as_str())?;
        authority.finish(authority.authorize(&target).await)?;
        Ok(authority)
    }

    async fn open_scoped_http(
        &self,
        server: &str,
        workspace: Option<&Path>,
        authority: Arc<ConnectionNetworkAuthority>,
        roots: Option<Vec<PathBuf>>,
    ) -> SdkResult<AuthorizedServer> {
        let completion = agena_plugin_host::current_plugin_call_completion().ok_or_else(|| {
            PluginError::internal("MCP HTTP requires an active host call lifetime")
        })?;
        let manager = authority.finish(
            self.manager
                .for_http_scope_in_workspace(server, authority.clone(), workspace)
                .await,
        )?;
        let cleanup = Arc::clone(&manager);
        tokio::spawn(async move {
            completion.wait().await;
            cleanup.shutdown_all().await;
        });
        if let Some(roots) = roots {
            authority.finish(manager.replace_roots(roots).await)?;
        }
        authority.finish(manager.reconnect(server).await)?;
        Ok(AuthorizedServer {
            manager,
            network: Some(authority),
        })
    }

    async fn open_scoped_stdio(
        &self,
        server: &str,
        spec: &ServerSpec,
        reconnect: bool,
    ) -> SdkResult<AuthorizedServer> {
        let Some(prepared) = self.prepare_stdio_sandbox(spec).await? else {
            return Err(PluginError::internal(
                "MCP server has no authorized transport",
            ));
        };
        let completion = if prepared.call_bound {
            Some(
                agena_plugin_host::current_plugin_call_completion().ok_or_else(|| {
                    PluginError::internal(
                        "MCP one-call sandbox requires an active host call lifetime",
                    )
                })?,
            )
        } else {
            None
        };
        let scope = prepared.scope.clone();
        let context = stdio_sandbox_context(prepared)?;
        let manager = if reconnect {
            self.manager
                .reconnect_in_sandbox_scope(server, context)
                .await
        } else {
            self.manager.for_sandbox_scope(server, context).await
        }
        .map_err(transport_error)?;
        if let Some(completion) = completion {
            let owner = Arc::downgrade(&self.manager);
            tokio::spawn(async move {
                completion.wait().await;
                if let Some(owner) = owner.upgrade() {
                    owner.release_sandbox_scope(&scope).await;
                }
            });
        }
        Ok(AuthorizedServer {
            manager,
            network: None,
        })
    }

    pub(super) async fn refresh_http_roots(
        &self,
        manager: &McpConnectionManager,
        authority: &ConnectionNetworkAuthority,
    ) -> SdkResult<()> {
        if let Some(roots) = self.session_roots().await? {
            authority.finish(manager.replace_roots(roots).await)?;
        }
        Ok(())
    }

    async fn session_roots(&self) -> SdkResult<Option<Vec<PathBuf>>> {
        self.host
            .get()
            .ok_or_else(|| PluginError::internal("MCP permission host is not initialized"))?
            .mcp_session_roots()
            .await
    }

    /// Connection probes are separate processes with the current call's exact
    /// policy. They never install an authorized spec into the shared catalog.
    pub(super) async fn prepare_probe_spec(&self, mut spec: ServerSpec) -> SdkResult<ServerSpec> {
        if let Some(prepared) = self.prepare_stdio_sandbox(&spec).await?
            && let ServerSpec::Stdio { cwd, sandbox, .. } = &mut spec
        {
            *cwd = Some(prepared.cwd.into());
            *sandbox = Some(serde_json::from_value(prepared.policy).map_err(|error| {
                PluginError::internal(format!("invalid host sandbox policy: {error}"))
            })?);
        }
        Ok(spec)
    }

    pub(super) async fn discovery_channel(
        &self,
    ) -> SdkResult<Option<agena_domain::ChannelAuthority>> {
        let context = self
            .host
            .get()
            .ok_or_else(|| PluginError::internal("MCP host unavailable"))?
            .companion_context()
            .await?;
        context
            .get("channel_authority")
            .filter(|value| !value.is_null())
            .map(|value| serde_json::from_value(value.clone()))
            .transpose()
            .map_err(|_| PluginError::internal("invalid channel tool discovery scope"))
    }

    pub(super) async fn scoped_catalogs(
        &self,
        channel: Option<&agena_domain::ChannelAuthority>,
    ) -> SdkResult<Vec<(String, Arc<DescriptorCatalog>)>> {
        let callback = current_host_callback_context().ok_or_else(|| {
            PluginError::internal("MCP discovery requires an active host callback")
        })?;
        let names = self.manager.server_names().await;
        let pending = Mutex::new(names.into_iter().filter(|name| {
            channel.is_none_or(|authority| {
                authority.active_at(chrono::Utc::now().timestamp_millis())
                    && (authority.source_admin || authority.grant.mcp_tools.contains_key(name))
            })
        }));
        let channel = channel
            .map(output::json_digest)
            .transpose()
            .map_err(|error| PluginError::internal_error(&error))?;
        let discover = || async {
            let mut catalogs = Vec::new();
            loop {
                let name = pending.lock().unwrap_or_else(|e| e.into_inner()).next();
                let Some(name) = name else {
                    return Ok::<_, PluginError>(catalogs);
                };
                let catalog = Box::pin(self.scoped_catalog(&name, &callback, channel)).await?;
                catalogs.push((name, catalog));
            }
        };
        // Poll a fixed number of workers in the originating call so every
        // operation inherits the same task-local host authority and lifetime.
        let (a, b, c, d) = tokio::try_join!(discover(), discover(), discover(), discover())?;
        Ok(a.into_iter().chain(b).chain(c).chain(d).collect())
    }

    async fn scoped_catalog(
        &self,
        server: &str,
        callback: &agena_plugin_host::sdk::host_api::HostCallbackContext,
        channel: Option<[u8; 32]>,
    ) -> SdkResult<Arc<DescriptorCatalog>> {
        let workspace = callback.workspace_root.as_deref().map(Path::new);
        let spec = self.scoped_server_spec(server, workspace).await?;
        let ServerSpec::Http { url, .. } = &spec else {
            let connection = self.open_scoped_stdio(server, &spec, false).await?;
            return Ok(Arc::new(load_catalog(&connection, server).await?));
        };
        let authority = self.authorize_http_origin(url).await?;
        let roots = self.session_roots().await?;
        let slot = self.discovery_catalogs.slot(DiscoveryScope {
            server: server.to_owned(),
            workspace: callback.workspace_root.clone(),
            roots: roots.clone(),
            session: callback.session_id.unwrap_or_default(),
            caller: callback.caller.clone(),
            channel,
        });
        let mut cached = slot.lock().await;
        let credential = credential_revision(&spec).await;
        if let Some(snapshot) = cached.as_ref()
            && snapshot.is_current(&spec, credential.as_ref())
            && authority.allows_cached_catalog(&snapshot.grant).await?
            && self.scoped_server_spec(server, workspace).await? == spec
            && credential_revision(&spec).await == credential
            && snapshot.is_current(&spec, credential.as_ref())
        {
            return Ok(Arc::clone(&snapshot.catalog));
        }

        *cached = None;
        authority.track_catalog(network_permission_target(url.as_str())?);
        let connection = self
            .open_scoped_http(server, workspace, authority.clone(), roots)
            .await?;
        let changes = connection
            .request(connection.manager.observe_tool_list_changes(server))
            .await?
            .map(|(changes, _closed)| {
                let generation = *changes.borrow();
                (changes, generation)
            });
        let catalog = Arc::new(load_catalog(&connection, server).await?);
        if let (Some(grant), Some(credential)) = (authority.catalog_grant(), credential)
            && credential_revision(&spec).await.as_ref() == Some(&credential)
            && self.scoped_server_spec(server, workspace).await? == spec
            && output::json_size(catalog.tools.as_ref(), CACHEABLE_CATALOG_BYTES)
                .map_err(|error| PluginError::internal_error(&error))?
                .is_some()
        {
            *cached = Some(DiscoverySnapshot {
                spec,
                credential,
                grant,
                catalog: Arc::clone(&catalog),
                changes,
                expires_at: Instant::now() + CATALOG_TTL,
            });
        }
        Ok(catalog)
    }
}

async fn load_catalog(connection: &AuthorizedServer, server: &str) -> SdkResult<DescriptorCatalog> {
    // This manager is authorized for one server. Initialization instructions
    // and descriptors come from its peer, never from the base manager.
    let instructions = connection
        .manager
        .statuses()
        .await
        .into_iter()
        .find(|status| status.name == server && status.connected)
        .and_then(|status| status.instructions)
        .map(|text| text.trim().to_owned())
        .filter(|text| !text.is_empty())
        .map(|text| output::excerpt(&text, 32 * 1024));
    let tools = connection
        .request(connection.manager.connected_tools(server))
        .await?;
    Ok(DescriptorCatalog {
        tools,
        instructions,
    })
}

pub(super) fn stdio_sandbox_context(
    prepared: HostPreparedProcessSandbox,
) -> SdkResult<McpSandboxContext> {
    Ok(McpSandboxContext {
        scope: prepared.scope,
        workspace_root: prepared.workspace_root.into(),
        cwd: prepared.cwd.into(),
        additional_working_directories: prepared.additional_working_directories,
        policy: serde_json::from_value(prepared.policy).map_err(|error| {
            PluginError::internal(format!("invalid host sandbox policy: {error}"))
        })?,
    })
}
