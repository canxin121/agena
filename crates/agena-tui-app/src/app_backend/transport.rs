//! Cloneable transport boundary between the TUI state machine and the owner
//! of session execution.
//!
//! The TUI is a pure HTTP client. [`TuiBackend`] contains only the public API
//! client plus the server workspace identity; it never owns a Runtime,
//! scheduler, provider client, session store, or execution lease.

mod config_mapping;
mod image_localization;
mod providers;
mod sessions;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
};

use agena_api::{
    commands::{Command, CommandResult},
    part::PartResource,
    resource::{ProviderSummaryResource, SessionExecutionResource},
};
use agena_client::AgenaClient;
#[cfg(test)]
use agena_provider::draft::ProviderConfigDraft;
use anyhow::{Context, Result, bail};
use base64::Engine as _;

pub(crate) use self::config_mapping::ProviderStudioSaveFailure;
#[cfg(test)]
use agena_api::management::provider::{
    ProviderAdapterModelsResource, ProviderAvailabilityStatus, ProviderStudioSaveResult,
    ProviderStudioValidationProblem,
};
#[cfg(test)]
use agena_client::ClientError;

#[cfg(test)]
use self::config_mapping::provider_studio_client_error;
use self::config_mapping::{
    config_and_layers_from_resolved_response, config_sources_from_layer_responses,
    load_configured_provider_models, permission_base_from_layer_response,
};
use self::image_localization::CachedImage;
use super::{LiveEvent, SessionRefresh};

/// Messages per transcript page: one page is a user message plus the AI reply
/// that answers it, so opening a session and scrolling up always show both.
/// The server counts a page in messages, so consecutive runs of one role (a
/// multi-round reply, or a burst of user sends) are never split.
pub(crate) const SESSION_TRANSCRIPT_PAGE_SIZE: u64 = 2;
pub(crate) const OLDER_TRANSCRIPT_PAGE_SIZE: u64 = 2;
/// Parts loaded per message. A message renders only its newest
/// `COLLAPSED_ACTIVITY_VISIBLE_COUNT` activities; everything older stays behind
/// the fold control's explicit "load n"/"load all" request.
pub(crate) const TRANSCRIPT_PART_PAGE_SIZE: u64 =
    agena_tui_transcript::COLLAPSED_ACTIVITY_VISIBLE_COUNT as u64;

#[derive(Debug, Clone)]
pub(crate) struct SessionTranscriptPage {
    pub parts: Vec<PartResource>,
    pub folds: Vec<agena_tui_transcript::TranscriptFold>,
    pub next_cursor: Option<String>,
    pub has_more: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct SessionStateWithTranscriptPage {
    pub execution: SessionExecutionResource,
    pub page: SessionTranscriptPage,
    /// State and page were read across a mutation; retain their parts and retry.
    pub needs_reconciliation: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackendMode {
    Remote,
}

#[derive(Clone)]
pub struct TuiBackend {
    inner: Arc<RemoteBackend>,
    /// Server-owned workspace path used only as a resource identity.
    workspace_root: Arc<PathBuf>,
    instance_id: Arc<str>,
    /// Empty client-local confinement root for media that has not been
    /// fetched through the authenticated workspace API.
    media_workspace: Arc<tempfile::TempDir>,
}

struct RemoteBackend {
    client: AgenaClient,
    workspace_id: i64,
    providers: tokio::sync::RwLock<Vec<ProviderSummaryResource>>,
    models: tokio::sync::RwLock<HashMap<String, Vec<agena_domain::Model>>>,
    configured_provider_adapter_models: tokio::sync::RwLock<
        HashMap<String, Vec<agena_api::resource::ProviderAdapterModelsResource>>,
    >,
    provider_drafts:
        tokio::sync::RwLock<HashMap<String, agena_provider::draft::ProviderConfigDraft>>,
    /// Cached configuration-source read model assembled over HTTP. Loaded at
    /// connect and refreshed before settings-studio rebuilds; settings reads
    /// are synchronous in the TUI event loop.
    config_sources: tokio::sync::RwLock<Option<agena_api::resource::ConfigJsonSources>>,
    permission_bases: tokio::sync::RwLock<HashMap<String, agena_domain::PermissionConfig>>,
    /// Authoritative runtime projection used for status and capability caches.
    runtime_status: tokio::sync::RwLock<Option<agena_api::resource::RuntimeStatusResponse>>,
    /// Cached control projection for Agena's own HTTP MCP surface.
    mcp_server_control: tokio::sync::RwLock<Option<serde_json::Value>>,
    /// Cached plugin surface catalog (display contributions, theme palettes, slash
    /// commands) fetched from the server. Plugin reads are synchronous in the
    /// TUI event loop.
    plugin_catalog: tokio::sync::RwLock<Option<agena_plugin_sdk::inspection::PluginSurfaceCatalog>>,
    /// Cached plugin statuses fetched from the server.
    plugin_statuses: tokio::sync::RwLock<Vec<agena_plugin_sdk::inspection::PluginStatus>>,
    /// Cached plugin details and logs used by the synchronous workbench model.
    plugin_inspects:
        tokio::sync::RwLock<HashMap<String, agena_plugin_sdk::inspection::PluginInspect>>,
    plugin_logs:
        tokio::sync::RwLock<HashMap<String, Vec<agena_plugin_sdk::inspection::PluginLogRecord>>>,
    /// Plugin-adjacent presentation metadata returned with the UI catalog.
    permission_tools: tokio::sync::RwLock<Vec<agena_api::resource::PermissionToolCatalogResource>>,
    plugin_notifications: tokio::sync::RwLock<Vec<agena_plugin_sdk::inspection::HostNotification>>,
    plugin_notifications_baseline: std::sync::OnceLock<i64>,
    activity_kinds: tokio::sync::RwLock<Vec<agena_domain::ActivityKind>>,
    /// Server-owned workspace inventory used by synchronous pickers/search.
    workspace_files: tokio::sync::RwLock<Option<agena_api::resource::WorkspaceFileTreeResource>>,
    // Search runs in the synchronous key handler. Share immutable snapshots
    // instead of cloning up to 50,000 paths on each character typed.
    workspace_file_index: arc_swap::ArcSwap<Vec<super::file_index::IndexedWorkspaceFile>>,
    /// Non-ignore-aware, shallow directory pages for path browsers. Keeping
    /// this separate prevents ignored build/config paths from disappearing
    /// while the workspace-wide mention index remains ignore-aware. Writes
    /// are single in-memory inserts, so a synchronous lock lets the TUI read
    /// authoritative pages instead of treating transient async lock
    /// contention as an empty directory.
    workspace_directory_cache:
        std::sync::RwLock<HashMap<String, Vec<agena_api::resource::WorkspaceFileNode>>>,
    workspace_image_data_urls: tokio::sync::RwLock<HashMap<(i64, String, String), CachedImage>>,
    /// Cached model-catalog page fetched from the server. The settings studio
    /// reads model counts synchronously inside the TUI event loop.
    model_catalog: tokio::sync::RwLock<Option<agena_api::resource::ModelCatalogListResponse>>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct WorkspacePathMetadata {
    pub(crate) is_directory: bool,
    pub(crate) size: Option<u64>,
}

fn find_workspace_file_node<'a>(
    nodes: &'a [agena_api::resource::WorkspaceFileNode],
    relative: &Path,
) -> Option<&'a agena_api::resource::WorkspaceFileNode> {
    let relative = relative.to_string_lossy().replace('\\', "/");
    for node in nodes {
        if node.path == relative {
            return Some(node);
        }
        if let Some(found) = find_workspace_file_node(&node.children, Path::new(&relative)) {
            return Some(found);
        }
    }
    None
}

fn collect_workspace_file_paths(
    nodes: &[agena_api::resource::WorkspaceFileNode],
    output: &mut Vec<PathBuf>,
) {
    for node in nodes {
        if node.kind == agena_api::resource::WorkspaceFileKind::File {
            output.push(PathBuf::from(&node.path));
        }
        collect_workspace_file_paths(&node.children, output);
    }
}

impl TuiBackend {
    pub(crate) async fn stream_content(
        &self,
        session_id: i64,
        id: agena_domain::ContentId,
        after: Option<agena_domain::ContentCursor>,
    ) -> Result<agena_client::ContentSubscription> {
        Ok(self
            .inner
            .client
            .stream_content(session_id, id, after, 64 * 1024)
            .await?)
    }

    pub(crate) async fn working_directories(
        &self,
        session_id: i64,
    ) -> Result<agena_domain::SessionWorkingDirectoriesView> {
        Ok(self.inner.client.working_directories(session_id).await?)
    }

    pub(crate) async fn register_working_directory(
        &self,
        session_id: i64,
        path: PathBuf,
        access: agena_domain::SessionWorkingDirectoryAccess,
    ) -> Result<agena_domain::SessionWorkingDirectoryRegistration> {
        Ok(self
            .inner
            .client
            .register_working_directory_with_access(session_id, path, access)
            .await?)
    }

    pub(crate) async fn remove_working_directory(
        &self,
        session_id: i64,
        path: PathBuf,
    ) -> Result<agena_domain::SessionWorkingDirectoryRemoval> {
        Ok(self
            .inner
            .client
            .remove_working_directory(session_id, path)
            .await?)
    }
    /// Pure in-memory transport fixture. Never handshakes with a real server.
    #[cfg(test)]
    pub(crate) fn isolated_test_backend(workspace_root: PathBuf) -> Self {
        Self {
            inner: Arc::new(RemoteBackend {
                client: AgenaClient::new("http://127.0.0.1:9").expect("test endpoint"),
                workspace_id: 1,
                providers: Default::default(),
                models: Default::default(),
                configured_provider_adapter_models: Default::default(),
                provider_drafts: Default::default(),
                config_sources: Default::default(),
                permission_bases: Default::default(),
                runtime_status: Default::default(),
                mcp_server_control: Default::default(),
                plugin_catalog: Default::default(),
                plugin_statuses: Default::default(),
                plugin_inspects: Default::default(),
                plugin_logs: Default::default(),
                permission_tools: Default::default(),
                plugin_notifications: Default::default(),
                plugin_notifications_baseline: Default::default(),
                activity_kinds: Default::default(),
                workspace_files: Default::default(),
                workspace_file_index: Default::default(),
                workspace_directory_cache: Default::default(),
                workspace_image_data_urls: Default::default(),
                model_catalog: Default::default(),
            }),
            instance_id: format!("inline-ui-test-{}", workspace_root.display()).into(),
            workspace_root: Arc::new(workspace_root),
            media_workspace: Arc::new(tempfile::tempdir().expect("test media root")),
        }
    }

    /// HTTP transport fixture backed only by the endpoint supplied by its test.
    #[cfg(test)]
    pub(crate) fn isolated_test_backend_with_endpoint(
        workspace_root: PathBuf,
        endpoint: &str,
    ) -> Self {
        let mut backend = Self::isolated_test_backend(workspace_root);
        Arc::get_mut(&mut backend.inner)
            .expect("unshared test backend")
            .client = AgenaClient::new(endpoint).expect("test endpoint");
        backend
    }

    /// Connect to and validate a server, then resolve the local
    /// workspace path into the server's public workspace identity.
    pub async fn connect_remote(
        server_url: impl AsRef<str>,
        workspace_root: PathBuf,
    ) -> Result<Self> {
        Self::connect_remote_authenticated(server_url, Some(workspace_root), None, None).await
    }

    pub async fn connect_remote_authenticated(
        server_url: impl AsRef<str>,
        workspace_root: Option<PathBuf>,
        server_token: Option<&str>,
        server_password: Option<&str>,
    ) -> Result<Self> {
        let client =
            AgenaClient::connect_server(server_url.as_ref(), server_token, server_password)
                .await
                .context("server readiness/authentication handshake failed")?;
        let identity = client
            .server_identity()
            .await
            .context("failed to load persistent server identity")?;
        let runtime_status = client
            .runtime_status()
            .await
            .context("failed to load the server runtime status")?;
        let workspace_root = match workspace_root {
            Some(workspace_root) => workspace_root,
            None => PathBuf::from(runtime_status.workspace_root.as_str()),
        };
        let workspace = client
            .command(Command::ResolveWorkspace(
                agena_api::commands::ResolveWorkspaceParams {
                    path: workspace_root.to_string_lossy().into_owned(),
                    create_if_missing: true,
                },
            ))
            .await
            .context("failed to resolve the TUI workspace through the server")?;
        let CommandResult::Workspace(workspace) = workspace else {
            bail!("server returned the wrong result while resolving the workspace");
        };
        let workspace_root = PathBuf::from(workspace.path.as_str());
        let providers = client.list_providers().await?;
        let mut models = HashMap::new();
        let mut configured_provider_adapter_models = HashMap::new();
        for provider in &providers {
            let (configured, local_models) = load_configured_provider_models(&client, provider)
                .await
                .with_context(|| {
                    format!(
                        "failed to load configured routes for {}",
                        provider.provider_id
                    )
                })?;
            models.insert(provider.provider_id.clone(), local_models);
            configured_provider_adapter_models.insert(provider.provider_id.clone(), configured);
        }
        let backend = Self {
            inner: Arc::new(RemoteBackend {
                client,
                workspace_id: workspace.id,
                providers: tokio::sync::RwLock::new(providers),
                models: tokio::sync::RwLock::new(models),
                configured_provider_adapter_models: tokio::sync::RwLock::new(
                    configured_provider_adapter_models,
                ),
                provider_drafts: Default::default(),
                config_sources: Default::default(),
                permission_bases: Default::default(),
                runtime_status: tokio::sync::RwLock::new(Some(runtime_status)),
                mcp_server_control: Default::default(),
                plugin_catalog: Default::default(),
                plugin_statuses: Default::default(),
                plugin_inspects: Default::default(),
                plugin_logs: Default::default(),
                permission_tools: Default::default(),
                plugin_notifications: Default::default(),
                plugin_notifications_baseline: Default::default(),
                activity_kinds: Default::default(),
                workspace_files: Default::default(),
                workspace_file_index: Default::default(),
                workspace_directory_cache: Default::default(),
                workspace_image_data_urls: Default::default(),
                model_catalog: Default::default(),
            }),
            workspace_root: Arc::new(workspace_root),
            instance_id: identity.instance_id.into(),
            media_workspace: Arc::new(
                tempfile::tempdir().context("failed to prepare the TUI media cache")?,
            ),
        };
        // Config/plugin snapshots are presentation metadata; a failure here
        // must not prevent the client from connecting and driving sessions,
        // but the diagnostic must remain observable.
        if let Err(error) = backend.refresh_config_sources().await {
            warn_initial_metadata_refresh("configuration sources", &error);
        }
        if let Err(error) = backend.refresh_provider_drafts().await {
            warn_initial_metadata_refresh("provider drafts", &error);
        }
        if let Err(error) = backend.refresh_plugin_runtime_snapshot().await {
            warn_initial_metadata_refresh("plugin runtime snapshot", &error);
        }
        if let Err(error) = backend.refresh_model_catalog_cache("", 0, 1).await {
            warn_initial_metadata_refresh("model catalog", &error);
        }
        // File mentions load the recursive index on first use. Connecting a
        // TUI must not crawl a home directory or trigger macOS privacy prompts.
        if let Err(error) = backend
            .refresh_workspace_directory(backend.workspace_root())
            .await
        {
            warn_initial_metadata_refresh("workspace directory", &error);
        }
        if let Err(error) = backend.refresh_mcp_server_control().await {
            warn_initial_metadata_refresh("MCP server control", &error);
        }
        Ok(backend)
    }

    pub fn mode(&self) -> BackendMode {
        BackendMode::Remote
    }

    pub fn is_remote(&self) -> bool {
        true
    }

    /// Remote paths are resource identities; never canonicalize them against
    /// the client machine when selecting durable client state.
    pub(crate) fn persistence_scope(&self) -> String {
        format!("{}\0{}", self.instance_id, self.workspace_root.display())
    }

    pub fn workspace_root(&self) -> &Path {
        self.workspace_root.as_path()
    }

    pub(crate) fn workspace_id(&self) -> i64 {
        self.inner.workspace_id
    }

    pub(crate) async fn upload_session_attachment(
        &self,
        session_id: Option<i64>,
        filename: &str,
        bytes: &[u8],
        mime: Option<&str>,
    ) -> Result<agena_api::resource::WorkspaceFileUploadResource> {
        let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
        if let Some(session) = session_id.filter(|id| agena_domain::is_acp_session_id(*id)) {
            return self
                .inner
                .client
                .upload_session_file(session, filename, encoded.as_str(), mime)
                .await
                .context("failed to prepare an ACP attachment");
        }
        let workspace_id = match session_id {
            Some(session) => match self.get_session(session).await?.workspace_id {
                Some(workspace_id) => workspace_id,
                None => {
                    return self
                        .inner
                        .client
                        .upload_session_file(session, filename, encoded.as_str(), mime)
                        .await
                        .context("failed to upload attachment into its owning session");
                }
            },
            None => self.inner.workspace_id,
        };
        self.inner
            .client
            .upload_workspace_file(workspace_id, filename, encoded.as_str(), mime)
            .await
            .context("failed to stage attachment for the project conversation")
    }

    pub(crate) fn media_workspace_root(&self) -> &Path {
        self.media_workspace.path()
    }

    /// Access to the HTTP client for operations ported to REST.
    pub(crate) fn client(&self) -> &AgenaClient {
        &self.inner.client
    }

    /// Read Agena's live MCP server control projection through the remote
    /// HTTP server. The TUI does not own an MCP runtime; this call always
    /// reaches the server process connected during startup.
    pub(crate) async fn mcp_server_control(&self) -> Result<serde_json::Value> {
        self.refresh_mcp_server_control().await
    }

    pub(crate) fn cached_mcp_server_control(&self) -> Option<serde_json::Value> {
        self.inner
            .mcp_server_control
            .try_read()
            .ok()
            .and_then(|guard| guard.clone())
    }

    pub(crate) async fn refresh_mcp_server_control(&self) -> Result<serde_json::Value> {
        let value = self
            .inner
            .client
            .mcp_server_control()
            .await
            .context("failed to read the Agena MCP server control state")?;
        *self.inner.mcp_server_control.write().await = Some(value.clone());
        Ok(value)
    }

    pub(crate) async fn toggle_mcp_server(&self) -> Result<serde_json::Value> {
        let current = self.mcp_server_control().await?;
        let enabled = current
            .get("enabled")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(true);
        let value = self
            .inner
            .client
            .update_mcp_server_control(!enabled, None)
            .await
            .context("failed to toggle the Agena MCP server")?;
        *self.inner.mcp_server_control.write().await = Some(value.clone());
        Ok(value)
    }

    pub(crate) async fn set_mcp_server_url(
        &self,
        server_url: Option<String>,
    ) -> Result<serde_json::Value> {
        let value = self
            .inner
            .client
            .set_mcp_server_url(server_url)
            .await
            .context("failed to update the Agena access URL")?;
        *self.inner.mcp_server_control.write().await = Some(value.clone());
        Ok(value)
    }

    /// The cached configuration-source read model, if it has been loaded from
    /// the server. Synchronous because settings presentation is built inside
    /// the TUI event loop.
    pub(crate) fn config_sources(&self) -> Option<agena_api::resource::ConfigJsonSources> {
        self.inner
            .config_sources
            .try_read()
            .ok()
            .and_then(|guard| guard.clone())
    }

    pub(crate) async fn refresh_permission_base(&self, layer: &str) -> Result<()> {
        let response = self
            .client()
            .settings_layer_value(layer, "permission")
            .await?;
        let permission = permission_base_from_layer_response(layer, &response)?;
        self.inner
            .permission_bases
            .write()
            .await
            .insert(layer.to_string(), permission);
        Ok(())
    }

    pub(crate) fn permission_base(&self, layer: &str) -> Result<agena_domain::PermissionConfig> {
        self.inner
            .permission_bases
            .try_read()
            .ok()
            .and_then(|bases| bases.get(layer).cloned())
            .context(
                "permission defaults or parent configuration have not been loaded from the server",
            )
    }

    pub(crate) fn runtime_status(&self) -> Option<agena_api::resource::RuntimeStatusResponse> {
        self.inner
            .runtime_status
            .try_read()
            .ok()
            .and_then(|guard| guard.clone())
    }

    pub(crate) async fn refresh_runtime_status_cache(
        &self,
    ) -> Result<agena_api::resource::RuntimeStatusResponse> {
        let status = self.inner.client.runtime_status().await?;
        *self.inner.runtime_status.write().await = Some(status.clone());
        Ok(status)
    }

    /// The resolved UI preferences projected from the server's effective
    /// configuration, for launching the terminal with the same
    /// theme/graphics/locale as an embedded runtime.
    pub fn tui_preferences(&self) -> crate::TuiPreferencesResource {
        super::config::ui_configuration(self)
    }

    /// Refresh the cached configuration-source read model from the server:
    /// the global config file, the workspace config file, and the resolved
    /// effective document. The resolved-config endpoint wraps the effective
    /// value and layer metadata in `{ config, meta }`.
    pub(crate) async fn refresh_config_sources(
        &self,
    ) -> Result<agena_api::resource::ConfigJsonSources> {
        let client = &self.inner.client;
        let global = client.settings_layer_value("global", "").await?;
        let workspace = client.settings_layer_value("workspace", "").await?;
        let resolved = client.resolved_config().await?;
        let (effective, applied_layers) = config_and_layers_from_resolved_response(resolved)?;
        let sources =
            config_sources_from_layer_responses(global, workspace, effective, applied_layers);
        *self.inner.config_sources.write().await = Some(sources.clone());
        Ok(sources)
    }

    pub(crate) async fn refresh_after_config_edit(&self, path: &str) -> Result<()> {
        self.refresh_config_sources().await?;
        let path = path.trim();
        let root = path.split('.').next().unwrap_or_default();
        match root {
            "providers" => {
                self.refresh_provider_runtime_snapshot().await?;
                return Ok(());
            }
            "plugins" => self.refresh_plugin_runtime_snapshot().await?,
            _ => {}
        }
        self.refresh_runtime_status_cache().await?;
        Ok(())
    }

    /// The cached plugin surface catalog, if loaded from the server.
    pub(crate) fn plugin_catalog(
        &self,
    ) -> Option<agena_plugin_sdk::inspection::PluginSurfaceCatalog> {
        self.inner
            .plugin_catalog
            .try_read()
            .ok()
            .and_then(|guard| guard.clone())
    }

    /// The cached plugin statuses, if loaded from the server.
    pub(crate) fn plugin_statuses(&self) -> Vec<agena_plugin_sdk::inspection::PluginStatus> {
        self.inner
            .plugin_statuses
            .try_read()
            .ok()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    /// Refresh the cached plugin snapshot from the server: statuses and the
    /// combined TUI/studio UI catalog.
    pub(crate) async fn refresh_plugin_runtime_snapshot(&self) -> Result<()> {
        self.refresh_plugin_presentation_snapshot().await?;
        let client = &self.inner.client;
        let statuses = client
            .plugin_statuses()
            .await?
            .items
            .into_iter()
            .map(|item| item.status)
            .collect::<Vec<_>>();
        let mut inspects = self.inner.plugin_inspects.read().await.clone();
        let mut logs = self.inner.plugin_logs.read().await.clone();
        inspects.retain(|plugin_id, _| {
            statuses
                .iter()
                .any(|status| status.plugin_id.to_string() == *plugin_id)
        });
        logs.retain(|plugin_id, _| {
            statuses
                .iter()
                .any(|status| status.plugin_id.to_string() == *plugin_id)
        });
        let mut requests = tokio::task::JoinSet::new();
        for status in &statuses {
            let plugin_id = status.plugin_id.to_string();
            let client = client.clone();
            requests.spawn(async move {
                let (inspect, logs) = tokio::join!(
                    client.plugin_inspect(plugin_id.as_str()),
                    client.plugin_logs(plugin_id.as_str(), None, 200),
                );
                (plugin_id, inspect, logs)
            });
        }
        while let Some(result) = requests.join_next().await {
            let Ok((plugin_id, inspect, plugin_logs)) = result else {
                continue;
            };
            if let Ok(response) = inspect {
                inspects.insert(plugin_id.clone(), response.plugin);
            }
            if let Ok(response) = plugin_logs {
                logs.insert(plugin_id, response.logs);
            }
        }
        *self.inner.plugin_statuses.write().await = statuses;
        *self.inner.plugin_inspects.write().await = inspects;
        *self.inner.plugin_logs.write().await = logs;
        Ok(())
    }

    /// Refresh only frame-consumed plugin presentation metadata. This is
    /// intentionally separate from workbench status/inspect/log reads so a
    /// run lifecycle signal costs one HTTP request instead of one per plugin.
    pub(crate) async fn refresh_plugin_presentation_snapshot(&self) -> Result<()> {
        let catalog_response = self.inner.client.plugin_surface_catalog().await?;
        if let Some(at_ms) = catalog_response.notifications_at_ms {
            let _ = self.inner.plugin_notifications_baseline.set(at_ms);
        }
        *self.inner.plugin_catalog.write().await = Some(catalog_response.catalog);
        *self.inner.permission_tools.write().await = catalog_response.permission_tools;
        *self.inner.plugin_notifications.write().await = catalog_response.notifications;
        *self.inner.activity_kinds.write().await = catalog_response.activity_kinds;
        Ok(())
    }

    pub(crate) fn permission_tools(
        &self,
    ) -> Vec<agena_api::resource::PermissionToolCatalogResource> {
        self.inner
            .permission_tools
            .try_read()
            .ok()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    pub(crate) fn plugin_notifications(
        &self,
    ) -> Vec<agena_plugin_sdk::inspection::HostNotification> {
        self.inner
            .plugin_notifications
            .try_read()
            .ok()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    pub(crate) fn plugin_notifications_baseline_ms(&self) -> i64 {
        self.inner
            .plugin_notifications_baseline
            .get()
            .copied()
            .unwrap_or_default()
    }

    pub(crate) fn activity_kinds(&self) -> Vec<agena_domain::ActivityKind> {
        self.inner
            .activity_kinds
            .try_read()
            .ok()
            .map(|guard| guard.clone())
            .filter(|kinds| !kinds.is_empty())
            .unwrap_or_else(agena_domain::builtin_activity_kinds)
    }

    pub(crate) async fn refresh_workspace_file_tree(&self) -> Result<()> {
        let value = self
            .inner
            .client
            .workspace_file_tree(self.inner.workspace_id, None, 64, 50_000, true)
            .await?;
        // Indexing and sorting large workspaces must not occupy a Tokio worker
        // (which may also be the thread driving the terminal event loop).
        let (tree, index) = tokio::task::spawn_blocking(move || {
            let mut index = Vec::new();
            collect_workspace_file_paths(&value.entries, &mut index);
            index.sort();
            let indexed = index
                .into_iter()
                .map(super::file_index::IndexedWorkspaceFile::new)
                .collect();
            (value, std::sync::Arc::new(indexed))
        })
        .await?;
        *self.inner.workspace_files.write().await = Some(tree);
        self.inner.workspace_file_index.store(index);
        Ok(())
    }

    pub(crate) fn workspace_file_index(
        &self,
    ) -> std::sync::Arc<Vec<super::file_index::IndexedWorkspaceFile>> {
        // Lock-free snapshot load: a concurrent server refresh never stalls a
        // keystroke or presents a transiently empty suggestion list.
        self.inner.workspace_file_index.load_full()
    }

    pub(crate) async fn refresh_workspace_directory(&self, path: &Path) -> Result<()> {
        let relative = self.workspace_relative_path(path);
        if relative.is_absolute()
            || relative.components().any(|component| {
                matches!(
                    component,
                    std::path::Component::ParentDir
                        | std::path::Component::RootDir
                        | std::path::Component::Prefix(_)
                )
            })
        {
            bail!("workspace directory path is outside the active server workspace");
        }
        let relative_text = relative.to_string_lossy().replace('\\', "/");
        let value = self
            .inner
            .client
            .workspace_file_tree(
                self.inner.workspace_id,
                (!relative_text.is_empty()).then_some(relative_text.as_str()),
                0,
                5_000,
                false,
            )
            .await?;
        let tree = value;
        self.inner
            .workspace_directory_cache
            .write()
            .map_err(|_| anyhow::anyhow!("workspace directory cache lock poisoned"))?
            .insert(tree.path, tree.entries);
        Ok(())
    }

    pub(crate) fn workspace_directory_entries(
        &self,
        path: &Path,
    ) -> Vec<agena_api::resource::WorkspaceFileNode> {
        let relative = self.workspace_relative_path(path);
        let relative_text = relative.to_string_lossy().replace('\\', "/");
        if let Some(entries) = self
            .inner
            .workspace_directory_cache
            .read()
            .ok()
            .and_then(|guard| guard.get(relative_text.as_str()).cloned())
        {
            return entries;
        }
        let tree = self
            .inner
            .workspace_files
            .try_read()
            .ok()
            .and_then(|guard| guard.clone());
        let Some(tree) = tree else {
            return Vec::new();
        };
        if relative.as_os_str().is_empty() {
            return tree.entries;
        }
        find_workspace_file_node(&tree.entries, relative.as_path())
            .filter(|node| node.kind == agena_api::resource::WorkspaceFileKind::Directory)
            .map(|node| node.children.clone())
            .unwrap_or_default()
    }

    pub(crate) fn workspace_path_metadata(&self, path: &Path) -> Option<WorkspacePathMetadata> {
        let relative = self.workspace_relative_path(path);
        if relative.as_os_str().is_empty() {
            return Some(WorkspacePathMetadata {
                is_directory: true,
                size: None,
            });
        }
        let node = self
            .inner
            .workspace_files
            .try_read()
            .ok()
            .and_then(|guard| guard.clone())
            .and_then(|tree| find_workspace_file_node(&tree.entries, relative.as_path()).cloned())
            .or_else(|| {
                self.inner
                    .workspace_directory_cache
                    .read()
                    .ok()
                    .and_then(|guard| {
                        guard.values().find_map(|entries| {
                            find_workspace_file_node(entries, relative.as_path()).cloned()
                        })
                    })
            })?;
        match node.kind {
            agena_api::resource::WorkspaceFileKind::Directory => Some(WorkspacePathMetadata {
                is_directory: true,
                size: None,
            }),
            agena_api::resource::WorkspaceFileKind::File => Some(WorkspacePathMetadata {
                is_directory: false,
                size: node.size,
            }),
            agena_api::resource::WorkspaceFileKind::Symlink
            | agena_api::resource::WorkspaceFileKind::Other => None,
        }
    }

    fn workspace_relative_path(&self, path: &Path) -> PathBuf {
        let relative = if path.is_absolute() {
            path.strip_prefix(self.workspace_root())
                .map(Path::to_path_buf)
                .unwrap_or_else(|_| path.to_path_buf())
        } else {
            path.to_path_buf()
        };
        // Cache keys come back from the server without trailing separators.
        // Rebuild from components so equivalent client inputs such as
        // `target`, `target/`, and `./target` address the same page.
        relative.components().collect()
    }

    pub(crate) async fn download_workspace_file(&self, path: &str) -> Result<(String, Vec<u8>)> {
        self.inner
            .client
            .download_workspace_file(self.inner.workspace_id, path)
            .await
            .context("failed to download the server workspace file")
    }

    pub(crate) fn plugin_inspect(
        &self,
        plugin_id: &str,
    ) -> Option<agena_plugin_sdk::inspection::PluginInspect> {
        self.inner
            .plugin_inspects
            .try_read()
            .ok()
            .and_then(|guard| guard.get(plugin_id.trim()).cloned())
    }

    pub(crate) fn plugin_logs(
        &self,
        plugin_id: &str,
        after_seq: Option<u64>,
        limit: usize,
    ) -> Vec<agena_plugin_sdk::inspection::PluginLogRecord> {
        let mut records = self
            .inner
            .plugin_logs
            .try_read()
            .ok()
            .and_then(|guard| guard.get(plugin_id.trim()).cloned())
            .unwrap_or_default();
        if let Some(after_seq) = after_seq {
            records.retain(|record| record.seq > after_seq);
        }
        if records.len() > limit {
            records.drain(..records.len() - limit);
        }
        records
    }

    pub async fn invoke_plugin_tool(
        &self,
        plugin_id: &str,
        tool_name: &str,
        input: serde_json::Value,
        session_id: Option<i64>,
    ) -> std::result::Result<agena_plugin_sdk::inspection::PluginToolInvokeResponse, anyhow::Error>
    {
        let response = if plugin_id == "agena.plan"
            && tool_name == "get"
            && let Some(session_id) = session_id
        {
            self.client().session_plan(session_id, false).await
        } else {
            self.client()
                .invoke_plugin_tool(plugin_id, tool_name, input, session_id)
                .await
        }
        .map_err(|error| {
            let context = format!(
                "failed to invoke plugin tool `{tool_name}` through the server: {}",
                error.operator_diagnostic()
            );
            anyhow::Error::from(error).context(context)
        })?;
        if tool_name != "get"
            && let Err(error) = self.refresh_plugin_presentation_snapshot().await
        {
            tracing::warn!(
                diagnostic = %agena_failure::diagnostic::format_error_chain(error.as_ref()),
                "plugin tool invocation succeeded, but refreshing the TUI plugin presentation snapshot failed"
            );
        }
        Ok(response)
    }

    /// Set a GLOBAL config file setting through the server, reloading the
    /// runtime when the edit requires it. The server validates the edit
    /// against the full composed configuration and owns the file write.
    pub async fn set_config_setting(
        &self,
        path: &str,
        value: serde_json::Value,
    ) -> std::result::Result<agena_api::resource::ConfigSettingsEditResponse, anyhow::Error> {
        let response = self
            .client()
            .set_settings_layer_value("global", path.trim(), value, false, true)
            .await
            .map_err(|error| {
                let context = format!(
                    "failed to set global config setting `{path}` through the server: {error}"
                );
                anyhow::Error::from(error).context(context)
            })?;
        self.refresh_after_config_edit(path).await.context(
            "the setting was saved but the TUI could not refresh its configuration snapshot",
        )?;
        Ok(response)
    }

    /// Delete a GLOBAL config file setting through the server, reloading the
    /// runtime when the edit requires it.
    pub async fn delete_config_setting(
        &self,
        path: &str,
    ) -> std::result::Result<agena_api::resource::ConfigSettingsEditResponse, anyhow::Error> {
        let response = self
            .client()
            .delete_settings_layer_value("global", path.trim(), false, true)
            .await
            .map_err(|error| {
                let context = format!(
                    "failed to delete global config setting `{path}` through the server: {error}"
                );
                anyhow::Error::from(error).context(context)
            })?;
        self.refresh_after_config_edit(path).await.context(
            "the setting was deleted but the TUI could not refresh its configuration snapshot",
        )?;
        Ok(response)
    }

    /// Set a WORKSPACE-scoped config file setting through the server,
    /// reloading the runtime when the edit requires it.
    pub async fn set_workspace_config_setting(
        &self,
        path: &str,
        value: serde_json::Value,
    ) -> std::result::Result<agena_api::resource::ConfigSettingsEditResponse, anyhow::Error> {
        let response = self
            .client()
            .set_settings_layer_value("workspace", path.trim(), value, false, true)
            .await
            .map_err(|error| {
                let context = format!(
                    "failed to set workspace config setting `{path}` through the server: {error}"
                );
                anyhow::Error::from(error).context(context)
            })?;
        self.refresh_after_config_edit(path).await.context(
            "the workspace setting was saved but the TUI could not refresh its configuration snapshot",
        )?;
        Ok(response)
    }

    /// Delete a WORKSPACE-scoped config file setting through the server,
    /// reloading the runtime when the edit requires it.
    pub async fn delete_workspace_config_setting(
        &self,
        path: &str,
    ) -> std::result::Result<agena_api::resource::ConfigSettingsEditResponse, anyhow::Error> {
        let response = self
            .client()
            .delete_settings_layer_value("workspace", path.trim(), false, true)
            .await
            .map_err(|error| {
                let context = format!(
                    "failed to delete workspace config setting `{path}` through the server: {error}"
                );
                anyhow::Error::from(error).context(context)
            })?;
        self.refresh_after_config_edit(path).await.context(
            "the workspace setting was deleted but the TUI could not refresh its configuration snapshot",
        )?;
        Ok(response)
    }

    /// Set a session's selected permission policy through the server.
    pub async fn set_session_permission(
        &self,
        session_id: i64,
        permission: agena_domain::PermissionConfig,
    ) -> std::result::Result<SessionExecutionResource, anyhow::Error> {
        let resource =
            agena_api::resource::PermissionConfigResource::try_from_configuration(&permission)
                .context("invalid session permission payload")?;
        self.client()
            .set_session_permission(session_id, resource)
            .await
            .map_err(|error| {
                let context =
                    format!("failed to update session permission through the server: {error}");
                anyhow::Error::from(error).context(context)
            })
    }
}

fn warn_initial_metadata_refresh(operation: &str, error: &anyhow::Error) {
    tracing::warn!(
        operation,
        diagnostic = %agena_failure::diagnostic::format_error_chain(error.as_ref()),
        "optional TUI startup metadata refresh failed"
    );
}

#[cfg(test)]
#[path = "transport/provider_studio_tests.rs"]
mod provider_studio_tests;
