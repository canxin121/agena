//! Runtime-owned MCP bridge configuration and connection composition.

use std::sync::Arc;

use agena_mcp_client::{
    FileTokenStore, McpConnectionManager, McpError, McpResult, McpStateStore, ReconnectPolicy,
    ServerSpec,
};
use agena_plugin_host::{PluginPackage, PluginsConfig};
use agena_runtime_config::{McpHttpAuthConfig, McpServerConfig};
use agena_storage::instance_state::InstanceStateRepository;
use async_trait::async_trait;

struct InstanceMcpStateStore(Arc<dyn InstanceStateRepository>);

#[async_trait]
impl McpStateStore for InstanceMcpStateStore {
    async fn get_json(&self, key: &str) -> McpResult<Option<String>> {
        self.0
            .get_payload(key)
            .await
            .map_err(|error| McpError::Transport(format!("MCP state store read failed: {error}")))
    }

    async fn set_json(&self, key: &str, payload: String) -> McpResult<()> {
        self.0
            .set_payload(key, payload)
            .await
            .map_err(|error| McpError::Transport(format!("MCP state store write failed: {error}")))
    }
}

// Keep the runtime composition boundary and plugin schema on one configuration
// definition. These must be derived from one definition so the
// UI schema agrees with the runtime parser.
pub(crate) use agena_runtime_config::{
    MCP_PLUGIN_ID, McpConfig, McpRuntimeConfig, mcp_config_from_plugins,
};

/// Returns `true` when the built-in static `agena.mcp` plugin bridge is enabled in `plugins`.
pub fn mcp_static_bridge_enabled(plugins: &PluginsConfig) -> bool {
    plugins
        .list
        .get(MCP_PLUGIN_ID)
        .is_some_and(|configured_plugin| {
            !configured_plugin.disabled()
                && matches!(configured_plugin.package, PluginPackage::Static { .. })
        })
}

/// Builds an `McpManager` from `config` using default runtime state and secret storage.
#[allow(dead_code)]
pub async fn build_mcp_manager(
    config: &McpConfig,
    client_name: impl Into<String>,
    client_version: impl Into<String>,
    workspace_root: &std::path::Path,
) -> Arc<McpConnectionManager> {
    build_mcp_manager_with_state(config, client_name, client_version, workspace_root, None).await
}

/// Builds an `McpManager` from `config` with explicit state, secret store, and sandbox/permission hooks.
pub async fn build_mcp_manager_with_state(
    config: &McpConfig,
    client_name: impl Into<String>,
    client_version: impl Into<String>,
    workspace_root: &std::path::Path,
    instance_state: Option<Arc<dyn InstanceStateRepository>>,
) -> Arc<McpConnectionManager> {
    let mut manager = McpConnectionManager::new(client_name.into(), client_version.into())
        .with_apps(true)
        .with_roots([workspace_root.to_path_buf()]);
    if config.runtime.token_store.enabled {
        manager.set_token_store(Arc::new(FileTokenStore::new()));
    }
    if let Some(state) = instance_state {
        manager.set_state_store(Arc::new(InstanceMcpStateStore(state)));
    }

    let manager = Arc::new(manager);
    let mut connections = tokio::task::JoinSet::new();
    for (name, server_config) in &config.servers {
        if !server_config.enabled() {
            continue;
        }
        let spec = match mcp_server_spec(name, server_config, workspace_root) {
            Ok(spec) => spec,
            Err(error) => {
                tracing::warn!(target: "agena::mcp", server = %name, %error, "invalid MCP connection configuration");
                continue;
            }
        };
        let manager = Arc::clone(&manager);
        let name = name.clone();
        let timeouts = server_config.timeouts().clone();
        connections.spawn(async move {
            let deferred = matches!(&spec, ServerSpec::Stdio { sandbox: None, .. });
            let result = manager.add_server_with_timeouts(
                &name,
                spec,
                std::time::Duration::from_millis(timeouts.connect_ms),
                std::time::Duration::from_millis(timeouts.request_ms),
            ).await;
            if let Err(error) = result {
                tracing::warn!(target: "agena::mcp", server = %name, category = %error.user_message(), "failed to connect MCP server");
            } else if deferred {
                tracing::info!(target: "agena::mcp", server = %name, "MCP stdio configured for scoped sandbox launch");
            } else {
                tracing::info!(target: "agena::mcp", server = %name, "connected MCP server");
            }
        });
        if connections.len() >= 4 {
            let _ = connections.join_next().await;
        }
    }
    while connections.join_next().await.is_some() {}
    if let Err(error) = manager.recover_persisted_tasks().await {
        tracing::warn!(target: "agena::mcp", %error, "failed to recover persisted MCP async tasks");
    }
    if config.runtime.reconnect.enabled {
        manager.start_reconnect_supervisor(ReconnectPolicy::new(
            std::time::Duration::from_millis(config.runtime.reconnect.initial_delay_ms),
            std::time::Duration::from_millis(config.runtime.reconnect.max_delay_ms),
            std::time::Duration::from_millis(config.runtime.reconnect.poll_interval_ms),
        ));
    }
    manager
}

/// Resolve the static MCP bridge configuration and compose its manager when enabled.
#[allow(dead_code)]
pub async fn build_configured_mcp_manager(
    plugins: &PluginsConfig,
    client_name: impl Into<String>,
    client_version: impl Into<String>,
    workspace_root: &std::path::Path,
) -> Result<Option<Arc<McpConnectionManager>>, String> {
    build_configured_mcp_manager_with_state(
        plugins,
        client_name,
        client_version,
        workspace_root,
        None,
    )
    .await
}

/// Extracts MCP configuration from `plugins` and builds an `McpManager` when the static bridge is enabled.
pub async fn build_configured_mcp_manager_with_state(
    plugins: &PluginsConfig,
    client_name: impl Into<String>,
    client_version: impl Into<String>,
    workspace_root: &std::path::Path,
    instance_state: Option<Arc<dyn InstanceStateRepository>>,
) -> Result<Option<Arc<McpConnectionManager>>, String> {
    let config = mcp_config_from_plugins(plugins)?;
    if !mcp_static_bridge_enabled(plugins) {
        return Ok(None);
    }
    Ok(Some(
        build_mcp_manager_with_state(
            &config,
            client_name,
            client_version,
            workspace_root,
            instance_state,
        )
        .await,
    ))
}

/// Validate and resolve a server definition without starting a process or
/// connecting to the endpoint. Relative working directories use this runtime's
/// workspace, never the process-wide current directory.
pub fn mcp_server_spec(
    name: &str,
    config: &McpServerConfig,
    workspace_root: &std::path::Path,
) -> Result<ServerSpec, String> {
    config.validate(name)?;
    Ok(match config {
        McpServerConfig::Stdio { process, tools, .. } => ServerSpec::Stdio {
            command: process.command.clone(),
            args: process.args.clone(),
            env: process
                .env
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            cwd: Some(match process.cwd.as_ref() {
                Some(path) if path.is_absolute() => path.clone(),
                Some(path) => workspace_root.join(path),
                None => workspace_root.to_owned(),
            }),
            tool_policy: agena_mcp_client::McpToolPolicy::Patterns {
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
            url: url::Url::parse(&endpoint.url).map_err(|_| "Invalid MCP HTTP endpoint.")?,
            transport: Default::default(),
            headers: endpoint
                .headers
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            auth: mcp_http_auth(auth.as_ref()),
            tool_policy: agena_mcp_client::McpToolPolicy::Patterns {
                include: tools.include.clone(),
                exclude: tools.exclude.clone(),
            },
        },
    })
}

fn mcp_http_auth(config: Option<&McpHttpAuthConfig>) -> Option<agena_mcp_client::HttpAuth> {
    config.map(|config| match config {
        McpHttpAuthConfig::Bearer { token } => agena_mcp_client::HttpAuth::Bearer(token.clone()),
        McpHttpAuthConfig::BearerFromEnv { env } => {
            agena_mcp_client::HttpAuth::BearerFromEnv(env.clone())
        }
        McpHttpAuthConfig::BearerFromStore => agena_mcp_client::HttpAuth::BearerFromStore,
        McpHttpAuthConfig::OAuth {
            scopes,
            client_id,
            client_secret,
            client_metadata_url,
        } => agena_mcp_client::HttpAuth::OAuth {
            scopes: scopes.clone(),
            registration: agena_mcp_client::McpOAuthRegistration {
                client_id: client_id.clone(),
                client_secret: client_secret.clone(),
                client_metadata_url: client_metadata_url.clone(),
            },
        },
        McpHttpAuthConfig::Custom { headers } => agena_mcp_client::HttpAuth::Custom(
            headers
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
        ),
    })
}
