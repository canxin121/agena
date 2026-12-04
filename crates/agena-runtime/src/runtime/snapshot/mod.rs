use std::{
    collections::BTreeMap,
    fmt,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use chrono::{DateTime, Utc};
mod builders;

use builders::*;

use crate::{
    AppError, ProviderAvailabilityStatus,
    authorization::ExecutionPrincipal,
    config::{ConfigLoader, LoadConfigRequest, ProcessEnvironment},
    provider::{ProviderRegistry, catalog_decoration_source},
    provider_composition::{compose_auth_methods, compose_provider_registry, studio_auth_methods},
    session::{ContextGovernor, SessionManager, SessionProcessor},
    tool::ToolExecutor,
};
use agena_bundled_plugins::tool::{BrowserSessionPool, DesktopWindowPool, browser_plugin_id};
use agena_domain::ModelRef;
use agena_plugin_host::PluginHost;
use agena_provider::{ModelCatalogResponse, ProviderHttpClientConfig, decorate_provider_models};
use agena_runtime::{
    ConfigResolutionMeta, ModelCatalogService, ResolvedConfig, ResolvedProviderConfig,
};
use agena_runtime_config::ConfigEnvironment;
use agena_runtime_provider::{AuthMethodRegistry, CredentialVault, ProviderError};
use agena_runtime_provider_adapters::config_support::registry::ProviderRegistryBuildReport;

pub(super) type RuntimeServices = agena_runtime::RuntimeServiceBundle<
    Arc<ProviderRegistry>,
    Arc<ProviderRegistry>,
    Arc<ModelCatalogService>,
    Arc<PluginHost>,
    Option<Arc<SessionManager>>,
    Option<Arc<agena_mcp_client::McpConnectionManager>>,
    Option<Arc<agena_lsp::LspRegistry>>,
>;

type SnapshotState = agena_runtime::RuntimeSnapshotState<Arc<ResolvedConfig>, RuntimeServices>;

fn resolve_bundled_plugins(
    configured: agena_plugin_host::PluginsConfig,
) -> Result<agena_plugin_host::PluginsConfig, AppError> {
    const RETIRED_MONITOR: &str = "agena.monitor";
    let mut bundled = agena_bundled_plugins::plugins::sources::bundled_plugin_entries();
    // Older profiles may patch, disable, or remove the former bundled default.
    if configured
        .profiles
        .values()
        .any(|profile| profile.plugins.contains_key(RETIRED_MONITOR))
    {
        bundled.insert(
            RETIRED_MONITOR.to_owned(),
            agena_plugin_host::ConfiguredPlugin::static_default(),
        );
    }
    let mut plugins = agena_runtime::merge_bundled_plugin_config(configured, bundled)
        .map_err(AppError::Config)?;
    plugins.list.retain(|id, plugin| {
        id != RETIRED_MONITOR
            || !matches!(plugin.package, agena_plugin_host::PluginPackage::Static {})
    });
    // Resolve the former interactive-only setting before validating the two manifests.
    let legacy_capture_console = plugins
        .list
        .get_mut(agena_bundled_plugins::tool::web_plugin_id())
        .filter(|web| matches!(web.package, agena_plugin_host::PluginPackage::Static {}))
        .and_then(|web| web.settings.get_mut("browser"))
        .and_then(serde_json::Value::as_object_mut)
        .and_then(|rendering| {
            rendering.remove("interaction_backend");
            rendering.remove("capture_console_text")
        });
    if let Some(capture_console) = legacy_capture_console
        && let Some(browser) = plugins
            .list
            .get_mut(agena_bundled_plugins::tool::browser_plugin_id())
        && matches!(browser.package, agena_plugin_host::PluginPackage::Static {})
    {
        if browser.settings.is_null() {
            browser.settings = serde_json::json!({});
        }
        if let Some(settings) = browser.settings.as_object_mut() {
            settings
                .entry("capture_console_text")
                .or_insert(capture_console);
        }
    }
    Ok(plugins)
}

fn use_instance_chrome_settings(project: &mut ResolvedConfig, instance: &ResolvedConfig) {
    let Some(project) = project
        .plugins
        .list
        .get_mut(browser_plugin_id())
        .filter(|plugin| matches!(plugin.package, agena_plugin_host::PluginPackage::Static {}))
    else {
        return;
    };
    let instance = instance
        .plugins
        .list
        .get(browser_plugin_id())
        .filter(|plugin| matches!(plugin.package, agena_plugin_host::PluginPackage::Static {}))
        .and_then(|plugin| plugin.settings.as_object());
    if project.settings.is_null() {
        project.settings = serde_json::json!({});
    }
    let Some(settings) = project.settings.as_object_mut() else {
        return;
    };
    // Both hosts use the same child process. A workspace can configure its
    // request and console behavior through its own Browser settings.
    for key in [
        "executable_path",
        "startup_timeout_secs",
        "idle_timeout_secs",
    ] {
        settings.remove(key);
        if let Some(value) = instance.and_then(|settings| settings.get(key)) {
            settings.insert(key.to_owned(), value.clone());
        }
    }
}

/// Connections handed to snapshot composition. The chat database backs
/// session and model-catalog storage; the scheduler database backs the cron
/// scheduler (`None` degrades the scheduler to its in-memory store).
#[derive(Clone, Default)]
pub(crate) struct SnapshotDatabases {
    pub(crate) chat: Option<Arc<agena_storage_sqlite::SqliteKernel>>,
    pub(crate) scheduler: Option<crate::scheduler_composition::SchedulerDatabase>,
}

pub(crate) struct RuntimeSnapshot {
    global_provider_configs: BTreeMap<String, ResolvedProviderConfig>,
    global_provider_registry: Arc<ProviderRegistry>,
    auth_methods: AuthMethodRegistry,
    global_auth_methods: AuthMethodRegistry,
    studio_auth_methods: AuthMethodRegistry,
    credential_vault: Arc<CredentialVault>,
    provider_config_env: Arc<dyn ConfigEnvironment>,
    degraded_providers: BTreeMap<String, ProviderError>,
    global_degraded_providers: BTreeMap<String, ProviderError>,
    plugin_shutdown: agena_runtime::PluginShutdownCoordinator,
    global_plugins: Arc<PluginHost>,
    global_plugin_config: agena_plugin_host::PluginsConfig,
    browser_sessions: BrowserSessionPool,
    desktop_windows: DesktopWindowPool,
    _global_mcp_manager: Option<Arc<agena_mcp_client::McpConnectionManager>>,
    _global_plugin_shutdown: Option<Arc<agena_runtime::CallbackOnDrop>>,
    _global_lsp_maintenance: Option<Arc<agena_runtime::AbortOnDrop>>,
    state: SnapshotState,
    resolution_meta: ConfigResolutionMeta,
    pub(super) host_client: Arc<super::host_client::RuntimeHostClient>,
    pub(super) global_host_client: Arc<super::host_client::RuntimeHostClient>,
    callback_server: Arc<super::callback_server::PluginCallbackServer>,
    pending_session_reconfiguration: parking_lot::Mutex<Option<PendingSessionReconfiguration>>,
}

pub(super) struct ProviderScope<'a> {
    pub(super) configs: &'a BTreeMap<String, ResolvedProviderConfig>,
    pub(super) registry: &'a ProviderRegistry,
    pub(super) auth_methods: &'a AuthMethodRegistry,
    degraded: &'a BTreeMap<String, ProviderError>,
}

const _: fn(&RuntimeSnapshot) = |snapshot| {
    fn assert_send_sync<T: Send + Sync>(_: &T) {}
    let RuntimeSnapshot {
        global_provider_configs,
        global_provider_registry,
        auth_methods,
        global_auth_methods,
        studio_auth_methods,
        credential_vault,
        provider_config_env,
        degraded_providers,
        global_degraded_providers,
        plugin_shutdown,
        global_plugins,
        global_plugin_config,
        browser_sessions,
        desktop_windows,
        _global_mcp_manager,
        _global_plugin_shutdown,
        _global_lsp_maintenance,
        state,
        resolution_meta,
        host_client,
        global_host_client,
        callback_server,
        pending_session_reconfiguration,
    } = snapshot;
    assert_send_sync(global_provider_configs);
    assert_send_sync(global_provider_registry);
    assert_send_sync(auth_methods);
    assert_send_sync(global_auth_methods);
    assert_send_sync(studio_auth_methods);
    assert_send_sync(credential_vault);
    assert_send_sync(provider_config_env);
    assert_send_sync(degraded_providers);
    assert_send_sync(global_degraded_providers);
    assert_send_sync(plugin_shutdown);
    assert_send_sync(global_plugins);
    assert_send_sync(global_plugin_config);
    assert_send_sync(browser_sessions);
    assert_send_sync(desktop_windows);
    assert_send_sync(_global_mcp_manager);
    assert_send_sync(_global_plugin_shutdown);
    assert_send_sync(_global_lsp_maintenance);
    assert_send_sync(state);
    assert_send_sync(resolution_meta);
    assert_send_sync(host_client);
    assert_send_sync(global_host_client);
    assert_send_sync(callback_server);
    assert_send_sync(pending_session_reconfiguration);
};

// SAFETY: Every field is exhaustively proven `Send + Sync` above. Explicit impls
// short-circuit cyclic auto-trait evaluation in `agena-runtime` and downstream crates.
unsafe impl Send for RuntimeSnapshot {}
unsafe impl Sync for RuntimeSnapshot {}

impl RuntimeSnapshot {
    pub(crate) async fn build(
        generation: u64,
        loader: &ConfigLoader<ProcessEnvironment>,
        load_request: &LoadConfigRequest,
        workspace_root: &Path,
        databases: SnapshotDatabases,
        existing_session_manager: Option<Arc<SessionManager>>,
        monitor_registry: Option<Arc<dyn crate::MonitorService>>,
    ) -> Result<Self, AppError> {
        Self::build_inner(
            generation,
            loader,
            load_request,
            workspace_root,
            databases,
            existing_session_manager,
            None,
            monitor_registry,
        )
        .await
    }

    /// Hot-reload variant that lets the new snapshot reuse plugin transports
    /// from the previous snapshot when the corresponding `plugins.list.<id>`
    /// entry is byte-identical. In-proc `Static` plugins are the exception:
    /// their instance binds the host handle during `meta/init`, so they are
    /// always recreated against the new handle instead of reused, keeping
    /// display contributions (plan chip, terminal activity) on the live host.
    /// Browser instances share one Chrome session pool across runtime reloads.
    pub(crate) async fn build_with_previous(
        generation: u64,
        loader: &ConfigLoader<ProcessEnvironment>,
        load_request: &LoadConfigRequest,
        workspace_root: &Path,
        databases: SnapshotDatabases,
        existing_session_manager: Option<Arc<SessionManager>>,
        previous: Arc<RuntimeSnapshot>,
        monitor_registry: Option<Arc<dyn crate::MonitorService>>,
    ) -> Result<Self, AppError> {
        Self::build_inner(
            generation,
            loader,
            load_request,
            workspace_root,
            databases,
            existing_session_manager,
            Some(previous),
            monitor_registry,
        )
        .await
    }

    #[allow(clippy::too_many_arguments)]
    fn build_inner<'a>(
        generation: u64,
        loader: &'a ConfigLoader<ProcessEnvironment>,
        load_request: &'a LoadConfigRequest,
        workspace_root: &'a Path,
        databases: SnapshotDatabases,
        existing_session_manager: Option<Arc<SessionManager>>,
        previous: Option<Arc<RuntimeSnapshot>>,
        monitor_registry: Option<Arc<dyn crate::MonitorService>>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Self, AppError>> + Send + 'a>>
    {
        Box::pin(Self::build_inner_impl(
            generation,
            loader,
            load_request,
            workspace_root,
            databases,
            existing_session_manager,
            previous,
            monitor_registry,
        ))
    }

    #[allow(clippy::too_many_arguments)]
    async fn build_inner_impl(
        generation: u64,
        loader: &ConfigLoader<ProcessEnvironment>,
        load_request: &LoadConfigRequest,
        workspace_root: &Path,
        databases: SnapshotDatabases,
        existing_session_manager: Option<Arc<SessionManager>>,
        previous: Option<Arc<RuntimeSnapshot>>,
        monitor_registry: Option<Arc<dyn crate::MonitorService>>,
    ) -> Result<Self, AppError> {
        let SnapshotDatabases {
            chat: session_kernel,
            scheduler: scheduler_database,
        } = databases;
        let global_loader = loader.clone();
        let global_request = load_request.clone();
        let mut global_resolution = crate::blocking::FILE_OPERATIONS
            .run(move || global_loader.load_global(&global_request))
            .await
            .map_err(|error| {
                AppError::Internal(format!("global config load worker failed: {error}"))
            })??;
        let worker_loader = loader.clone();
        let request = load_request.clone();
        let mut resolution = crate::blocking::FILE_OPERATIONS
            .run(move || worker_loader.load(&request))
            .await
            .map_err(|error| AppError::Internal(format!("config load worker failed: {error}")))??;
        // Bundled implementations are a composition concern: the pure
        // config crate cannot depend on concrete plugin factories. Inject the
        // bundled entries before any plugin-dependent service is built so
        // user entries still override the bundled defaults by plugin id.
        resolution.config.plugins = resolve_bundled_plugins(resolution.config.plugins)?;
        global_resolution.config.plugins =
            resolve_bundled_plugins(global_resolution.config.plugins)?;
        use_instance_chrome_settings(&mut resolution.config, &global_resolution.config);
        // Only process initialization uses this instance location. Per-session
        // executors clear it when binding a global session.
        let global_config_path = std::path::absolute(&global_resolution.meta.config_path)?;
        let global_internal_root = global_config_path
            .parent()
            .ok_or_else(|| AppError::Config("global config path has no parent directory".into()))?;
        let mcp_state = session_kernel
            .as_ref()
            .map(|kernel| kernel.instance_state.clone());
        let mcp_manager = agena_runtime::build_configured_mcp_manager_with_state(
            &resolution.config.plugins,
            agena_domain::AGENA_CLIENT_NAME,
            agena_domain::AGENA_CLIENT_VERSION,
            workspace_root,
            mcp_state.clone(),
        )
        .await
        .map_err(AppError::Config)?;
        let global_mcp_manager = agena_runtime::build_configured_mcp_manager_with_state(
            &global_resolution.config.plugins,
            agena_domain::AGENA_CLIENT_NAME,
            agena_domain::AGENA_CLIENT_VERSION,
            global_internal_root,
            mcp_state,
        )
        .await
        .map_err(AppError::Config)?;
        let (previous_host, previous_config) = previous
            .as_ref()
            .map(|prev| {
                (
                    Some(prev.plugin_manager()),
                    Some(prev.plugin_config().clone()),
                )
            })
            .unwrap_or((None, None));
        let callback_server = match &previous {
            Some(previous) => previous.callback_server.clone(),
            None => super::callback_server::PluginCallbackServer::start().await?,
        };
        let host_client =
            super::host_client::RuntimeHostClient::candidate(generation, &resolution)?;
        let global_host_client =
            super::host_client::RuntimeHostClient::candidate(generation, &global_resolution)?;
        let browser_sessions = previous.as_ref().map_or_else(
            || {
                BrowserSessionPool::with_storage(
                    host_client.clone(),
                    global_internal_root.join("browser-contexts"),
                )
            },
            |previous| previous.browser_sessions.clone(),
        );
        let desktop_windows = previous
            .as_ref()
            .map(|previous| previous.desktop_windows.clone())
            .unwrap_or_default();
        let plugins = build_plugin_services(
            agena_runtime::PluginCompositionInputs {
                sandbox_enabled: resolution.config.sandbox,
                plugin_config: resolution.config.plugins.clone(),
                workspace_root: resolution
                    .meta
                    .config_path
                    .parent()
                    .unwrap_or_else(|| Path::new(".")),
                previous_host,
                previous_config,
                mcp_manager: mcp_manager.clone(),
                callback_base_url: callback_server.base_url.clone(),
                callback_dispatcher: callback_server.dispatcher.clone(),
                host_client: host_client.clone(),
            },
            session_kernel
                .as_ref()
                .map(|kernel| agena_bundled_plugins::tool::NotificationSource {
                    reader: kernel.ports.reader.clone(),
                    state: kernel.instance_state.clone(),
                }),
            browser_sessions.clone(),
            desktop_windows.clone(),
        )
        .await?;
        // Own successful plugin initialization across every later service
        // build error and cancellation, before awaiting provider composition.
        let plugin_shutdown_coordinator = previous
            .as_ref()
            .map(|previous| previous.plugin_shutdown.clone())
            .unwrap_or_default();
        let plugin_shutdown = match plugin_shutdown_coordinator.register(Arc::clone(&plugins)) {
            Ok(guard) => guard,
            Err(mut report) => {
                report
                    .failures
                    .extend(plugins.shutdown_report().await.failures);
                return Err(AppError::Internal(report.to_string()));
            }
        };
        let global_plugins = build_plugin_services(
            agena_runtime::PluginCompositionInputs {
                sandbox_enabled: global_resolution.config.sandbox,
                plugin_config: global_resolution.config.plugins.clone(),
                workspace_root: global_internal_root,
                previous_host: previous
                    .as_ref()
                    .map(|prev| Arc::clone(&prev.global_plugins)),
                previous_config: previous
                    .as_ref()
                    .map(|prev| prev.global_plugin_config.clone()),
                mcp_manager: global_mcp_manager.clone(),
                callback_base_url: callback_server.base_url.clone(),
                callback_dispatcher: callback_server.dispatcher.clone(),
                host_client: global_host_client.clone(),
            },
            session_kernel
                .as_ref()
                .map(|kernel| agena_bundled_plugins::tool::NotificationSource {
                    reader: kernel.ports.reader.clone(),
                    state: kernel.instance_state.clone(),
                }),
            browser_sessions.clone(),
            desktop_windows.clone(),
        )
        .await?;
        let global_plugin_shutdown =
            match plugin_shutdown_coordinator.register(Arc::clone(&global_plugins)) {
                Ok(guard) => guard,
                Err(mut report) => {
                    report
                        .failures
                        .extend(global_plugins.shutdown_report().await.failures);
                    return Err(AppError::Internal(report.to_string()));
                }
            };
        // Bind the vault to the resolved instance root and keep its refresh locks across reloads.
        let layout = agena_storage_layout::StorageLayout::new(global_internal_root);
        let credential_vault = previous
            .as_ref()
            .filter(|previous| previous.provider_config_env.storage_layout() == layout)
            .map_or_else(
                || Arc::new(CredentialVault::at_secrets_dir(layout.secrets_dir())),
                |previous| previous.credential_vault(),
            );
        let provider_config_env: Arc<dyn ConfigEnvironment> =
            Arc::new(ProviderConfigEnvironment(layout));
        let http = ProviderRegistry::build_http_client(ProviderHttpClientConfig::default())?;
        let auth_methods = compose_auth_methods(
            &plugins,
            http.clone(),
            provider_config_env.clone(),
            "workspace",
        )
        .await?;
        let global_auth_methods =
            compose_auth_methods(&global_plugins, http, provider_config_env.clone(), "global")
                .await?;
        let studio_auth_methods = studio_auth_methods(&global_auth_methods, &auth_methods)?;
        let catalog_source_providers = compose_provider_registry(
            &resolution.config.providers,
            None,
            &plugins,
            &auth_methods,
            credential_vault.clone(),
            provider_config_env.clone(),
        )
        .await?;
        let model_catalog = ModelCatalogService::compose_repository(
            session_kernel
                .as_ref()
                .map(|kernel| kernel.model_catalog.clone()),
        )
        .await
        .map_err(|error| AppError::config_error(&error))?;
        let catalog_snapshot = model_catalog.snapshot();
        let ProviderRegistryBuildReport {
            registry: providers,
            degraded: degraded_providers,
        } = compose_provider_registry(
            &resolution.config.providers,
            Some(&catalog_snapshot),
            &plugins,
            &auth_methods,
            credential_vault.clone(),
            provider_config_env.clone(),
        )
        .await?;
        let ProviderRegistryBuildReport {
            registry: global_providers,
            degraded: global_degraded_providers,
        } = compose_provider_registry(
            &global_resolution.config.providers,
            Some(&catalog_snapshot),
            &global_plugins,
            &global_auth_methods,
            credential_vault.clone(),
            provider_config_env.clone(),
        )
        .await?;
        let providers = Arc::new(providers);
        let global_providers = Arc::new(global_providers);
        let global_session_config =
            agena_runtime::session_build_config_from_resolved(&global_resolution.config);
        // Notify plugins of the resolved config (best-effort).
        agena_runtime::dispatch_config_if_nonempty(plugins.clone(), host_client.config_value())
            .await;
        agena_runtime::dispatch_config_if_nonempty(
            global_plugins.clone(),
            global_host_client.config_value(),
        )
        .await;
        let (global_lsp_registry, global_lsp_maintenance) = agena_runtime::compose_lsp_services(
            &global_resolution.config.plugins,
            global_internal_root,
            agena_domain::AGENA_CLIENT_NAME,
            agena_domain::AGENA_CLIENT_VERSION,
        )
        .map_err(AppError::Config)?;
        let (lsp_registry, lsp_maintenance) = agena_runtime::compose_lsp_services(
            &resolution.config.plugins,
            workspace_root,
            agena_domain::AGENA_CLIENT_NAME,
            agena_domain::AGENA_CLIENT_VERSION,
        )
        .map_err(AppError::Config)?;
        let session_build_config =
            agena_runtime::session_build_config_from_resolved(&resolution.config);
        let (session_manager, pending_session_reconfiguration) =
            if let Some(db) = session_kernel.as_ref() {
                let (manager, pending) = build_or_prepare_session_manager(
                    agena_runtime::SessionCompositionInputs {
                        existing: existing_session_manager,
                        database: db,
                        providers: Arc::clone(&providers),
                        plugins: Arc::clone(&plugins),
                        lsp_registry: lsp_registry.clone(),
                        workspace_root,
                        config: &session_build_config,
                        mcp_manager: mcp_manager.clone(),
                        monitor_registry: monitor_registry.clone(),
                        scheduler_database: scheduler_database.clone(),
                    },
                    global_providers.clone(),
                    Arc::clone(&global_plugins),
                    global_mcp_manager.clone(),
                    global_lsp_registry,
                    global_internal_root,
                    &global_session_config,
                );
                (Some(manager), pending)
            } else {
                (None, None)
            };
        // there is no persisted event store to resume: interrupted-run
        // reconciliation is deferred to `SessionManager::get_session` on open
        // (17.4), so there is nothing to do here.
        let services = agena_runtime::RuntimeServiceBundle::new(
            providers,
            Arc::new(catalog_source_providers.registry),
            model_catalog,
            plugins,
            session_manager,
            mcp_manager,
            lsp_registry,
            lsp_maintenance,
            None,
            plugin_shutdown,
        );
        let tasks = agena_runtime::RuntimeTaskState::new(agena_runtime::runtime_watch_paths(
            resolution.meta.config_path.as_path(),
            resolution.meta.project_config_path.as_path(),
            &resolution.config.plugins,
        ));

        let config = resolution.config;
        let meta = resolution.meta;
        Ok(Self {
            plugin_shutdown: plugin_shutdown_coordinator,
            global_plugins,
            global_plugin_config: global_resolution.config.plugins,
            browser_sessions,
            desktop_windows,
            _global_mcp_manager: global_mcp_manager,
            _global_plugin_shutdown: global_plugin_shutdown,
            _global_lsp_maintenance: global_lsp_maintenance,
            state: agena_runtime::compose_runtime_snapshot_state(
                agena_runtime::RuntimeSnapshotCompositionInputs {
                    generation,
                    resolution: Arc::new(config),
                    services,
                    tasks,
                },
            ),
            resolution_meta: meta,
            global_provider_configs: global_resolution.config.providers,
            global_provider_registry: global_providers,
            auth_methods,
            global_auth_methods,
            studio_auth_methods,
            credential_vault,
            provider_config_env,
            degraded_providers,
            global_degraded_providers,
            host_client,
            global_host_client,
            callback_server,
            pending_session_reconfiguration: parking_lot::Mutex::new(
                pending_session_reconfiguration,
            ),
        })
    }

    pub(super) fn global_plugin_manager(&self) -> Arc<PluginHost> {
        Arc::clone(&self.global_plugins)
    }

    pub(super) fn browser_controller(
        &self,
    ) -> Arc<dyn agena_plugin_sdk::browser::BrowserController> {
        let fake_ip_ranges = self
            .global_plugin_config
            .list
            .get(browser_plugin_id())
            .and_then(|entry| entry.settings.get("fake_ip_ranges"))
            .and_then(|value| value.as_array())
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        self.browser_sessions.controller(fake_ip_ranges)
    }

    /// Apply a prepared shared-manager update only while the caller owns the
    /// runtime publication guard. Dropping an unpublished snapshot leaves the
    /// live manager and its generation ownership unchanged.
    pub(super) fn publish_session_configuration(&self) {
        let pending = self.pending_session_reconfiguration.lock().take();
        if let Some(pending) = pending {
            pending.publish(&self.session_manager().expect("prepared session manager"));
        }
    }

    pub(crate) fn generation(&self) -> u64 {
        self.state.metadata().generation()
    }

    pub(crate) fn loaded_at(&self) -> DateTime<Utc> {
        self.state.metadata().loaded_at()
    }

    pub(crate) fn provider_configs(&self) -> &BTreeMap<String, ResolvedProviderConfig> {
        &self.state.resolution().providers
    }

    pub(super) fn global_provider_configs(&self) -> &BTreeMap<String, ResolvedProviderConfig> {
        &self.global_provider_configs
    }

    pub(super) fn workspace_providers(&self) -> ProviderScope<'_> {
        ProviderScope {
            configs: self.provider_configs(),
            registry: &self.state.services().providers,
            auth_methods: &self.auth_methods,
            degraded: &self.degraded_providers,
        }
    }

    pub(super) fn global_providers(&self) -> ProviderScope<'_> {
        ProviderScope {
            configs: self.global_provider_configs(),
            registry: &self.global_provider_registry,
            auth_methods: &self.global_auth_methods,
            degraded: &self.global_degraded_providers,
        }
    }

    pub(super) fn providers_for_workspace(&self, workspace_id: Option<i64>) -> ProviderScope<'_> {
        if workspace_id.is_some() {
            self.workspace_providers()
        } else {
            self.global_providers()
        }
    }

    pub(super) fn studio_auth_methods(&self) -> &AuthMethodRegistry {
        &self.studio_auth_methods
    }

    pub(super) fn credential_vault(&self) -> Arc<CredentialVault> {
        Arc::clone(&self.credential_vault)
    }

    pub(super) fn provider_config_env(&self) -> Arc<dyn ConfigEnvironment> {
        Arc::clone(&self.provider_config_env)
    }

    pub(super) fn provider_availability(&self) -> BTreeMap<String, ProviderAvailabilityStatus> {
        let scope = self.workspace_providers();
        scope
            .registry
            .provider_ids()
            .into_iter()
            .map(|id| (id, ProviderAvailabilityStatus::Available))
            .chain(scope.degraded.iter().map(|(id, error)| {
                (
                    id.clone(),
                    ProviderAvailabilityStatus::Unavailable {
                        reason: error.to_string(),
                    },
                )
            }))
            .collect()
    }

    pub(crate) fn plugin_storage(&self) -> Arc<dyn crate::plugins::storage::PluginStorage> {
        Arc::new(crate::plugins::storage::FilePluginStorage::new(
            crate::plugins::storage::default_storage_root(),
        ))
    }

    pub(crate) fn plugin_secret_store(
        &self,
    ) -> Arc<dyn crate::plugins::storage::PluginSecretStore> {
        Arc::new(crate::plugins::storage::PluginFileSecretStore::new())
    }

    pub(crate) fn config_value(&self) -> Result<serde_json::Value, serde_json::Error> {
        agena_runtime::config_resolution_json_value(&agena_runtime::ConfigResolution {
            config: self.state.resolution().as_ref().clone(),
            meta: self.resolution_meta.clone(),
        })
    }

    pub(crate) fn resolved_config_value(&self) -> Result<serde_json::Value, serde_json::Error> {
        agena_runtime::resolved_config_json_value(self.state.resolution().as_ref())
    }

    pub(crate) fn sandbox_enabled(&self) -> bool {
        self.state.resolution().sandbox
    }

    pub(crate) fn resource_guard(&self) -> bool {
        self.state.resolution().resource_guard
    }

    pub(crate) fn tracing_config(&self) -> &agena_runtime::RuntimeTracingConfiguration {
        &self.state.resolution().tracing
    }

    pub(crate) fn plugin_config(&self) -> &agena_plugin_host::PluginsConfig {
        &self.state.resolution().plugins
    }

    pub(crate) fn default_selection(&self) -> agena_domain::ExecutionSelection {
        self.state.resolution().default_selection.clone()
    }

    pub(crate) fn config_path(&self) -> &Path {
        self.resolution_meta.config_path.as_path()
    }

    pub(crate) fn project_config_path(&self) -> &Path {
        self.resolution_meta.project_config_path.as_path()
    }

    pub(crate) fn config_found(&self) -> bool {
        self.resolution_meta.config_found
    }

    pub(crate) fn project_config_found(&self) -> bool {
        self.resolution_meta.project_config_found
    }

    pub(crate) fn applied_layer_descriptions(&self) -> Vec<String> {
        self.resolution_meta.applied_layer_descriptions()
    }

    pub(crate) fn provider_registry(&self) -> Arc<ProviderRegistry> {
        Arc::clone(&self.state.services().providers)
    }

    pub(crate) fn catalog_source_provider_registry(&self) -> Arc<ProviderRegistry> {
        Arc::clone(&self.state.services().catalog_source_providers)
    }

    pub(crate) fn model_catalog(&self) -> Arc<ModelCatalogService> {
        Arc::clone(&self.state.services().model_catalog)
    }

    pub(crate) fn model_catalog_response(&self) -> ModelCatalogResponse {
        self.state.services().model_catalog.snapshot().to_response()
    }

    pub(crate) fn mcp_manager(&self) -> Option<Arc<agena_mcp_client::McpConnectionManager>> {
        self.state.services().mcp_manager.clone()
    }

    pub(crate) fn lsp_registry(&self) -> Option<Arc<agena_lsp::LspRegistry>> {
        self.state.services().lsp_registry.clone()
    }

    /// Fold each route's saved definition over the entry it resolves to.
    ///
    /// Catalog decoration only sees the live listing and the catalog entry; it
    /// never sees the fields the user saved on the route. Re-applying the saved
    /// definition here makes the route's own values win over both, which is the
    /// same precedence the editor and the configured projections use.
    fn apply_saved_route_definitions(
        configured: Option<&ResolvedProviderConfig>,
        models: &mut [agena_domain::Model],
    ) {
        let Some(configured) = configured else {
            return;
        };
        for model in models {
            let Some(adapter_id) = model.adapter_id.as_ref() else {
                continue;
            };
            let route = (adapter_id.to_string(), model.id.to_string());
            let Some(saved) = configured.models.get(&route) else {
                continue;
            };
            let capabilities = model.capabilities.clone();
            let metadata = model.metadata.clone();
            let mut next = agena_provider::apply_configured_definition_as_authority(
                &saved.definition,
                &capabilities,
                &metadata,
                model.clone(),
            );
            agena_provider::apply_configured_display_name(&saved.definition, &mut next, false);
            next.native_compaction = saved.native_compaction;
            *model = next;
        }
    }

    pub(crate) fn configured_local_models(
        &self,
        provider_id: &str,
    ) -> Result<Vec<agena_domain::Model>, AppError> {
        let Some(configured) = self.provider_configs().get(provider_id) else {
            return Ok(Vec::new());
        };
        let enabled_adapter_ids = agena_runtime::configured_enabled_adapter_ids(configured);
        let models = agena_runtime::configured_local_models(provider_id, configured);
        let provider = self
            .state
            .services()
            .providers
            .get(provider_id)
            .ok_or_else(|| AppError::Config(format!("provider not found: {provider_id}")))?;
        let provider_record = self
            .state
            .services()
            .model_catalog
            .effective_provider_record(&enabled_adapter_ids)
            .unwrap_or_default();
        let local_provider_record = agena_provider::ModelCatalogProviderRecord {
            models: provider_record.models,
            appendable_model_ids: Default::default(),
        };
        let mut models = decorate_provider_models(
            &catalog_decoration_source(provider.as_ref()),
            &local_provider_record,
            models,
        );
        Self::apply_saved_route_definitions(Some(configured), &mut models);
        Ok(models)
    }

    pub(crate) async fn discover_provider_models(
        &self,
        provider_id: &str,
    ) -> Result<agena_provider::ProviderModelDiscovery, AppError> {
        self.discover_provider_models_in_scope(provider_id, &self.workspace_providers())
            .await
    }

    pub(super) async fn discover_provider_models_in_scope(
        &self,
        provider_id: &str,
        scope: &ProviderScope<'_>,
    ) -> Result<agena_provider::ProviderModelDiscovery, AppError> {
        if let Some(error) = scope.degraded.get(provider_id) {
            return Err(AppError::config_error(error));
        }
        let mut discovery = scope.registry.discover_models(provider_id).await?;
        let configured = scope.configs.get(provider_id);
        let adapter_ids = configured
            .map(agena_runtime::configured_enabled_adapter_ids)
            .unwrap_or_default();
        if let Some(mut record) = self
            .state
            .services()
            .model_catalog
            .effective_provider_record(&adapter_ids)
        {
            // Catalog data enriches discovered/configured routes; it cannot
            // assert that this account exposes an otherwise unlisted model.
            record.appendable_model_ids.clear();
            let provider = scope
                .registry
                .get(provider_id)
                .ok_or_else(|| AppError::Config(format!("provider not found: {provider_id}")))?;
            let source = catalog_decoration_source(provider.as_ref());
            for entry in &mut discovery.models {
                let mut models =
                    decorate_provider_models(&source, &record, vec![entry.model.clone()]);
                entry.model = models.remove(0);
            }
            let mut discovered = discovery
                .models
                .iter()
                .map(|entry| entry.model.clone())
                .collect::<Vec<_>>();
            Self::apply_saved_route_definitions(configured, &mut discovered);
            for (entry, model) in discovery.models.iter_mut().zip(discovered) {
                entry.model = model;
            }
        }
        Ok(discovery)
    }

    pub(crate) async fn list_provider_models(
        &self,
        provider_id: &str,
    ) -> Result<Vec<agena_domain::Model>, AppError> {
        let models = self
            .state
            .services()
            .providers
            .list_models(provider_id)
            .await?;
        let adapter_ids = self
            .provider_configs()
            .get(provider_id)
            .map(agena_runtime::configured_enabled_adapter_ids)
            .unwrap_or_default();
        let Some(provider_record) = self
            .state
            .services()
            .model_catalog
            .effective_provider_record(&adapter_ids)
        else {
            return Ok(models);
        };
        let provider = self
            .state
            .services()
            .providers
            .get(provider_id)
            .ok_or_else(|| AppError::Config(format!("provider not found: {provider_id}")))?;
        let mut models = decorate_provider_models(
            &catalog_decoration_source(provider.as_ref()),
            &provider_record,
            models,
        );
        Self::apply_saved_route_definitions(self.provider_configs().get(provider_id), &mut models);
        Ok(models)
    }

    pub(crate) fn resolve_model_target(
        &self,
        target: &str,
        model: Option<&str>,
    ) -> Result<ModelRef, AppError> {
        Ok(self
            .state
            .services()
            .providers
            .resolve_model_target(target, model)?)
    }

    pub(crate) fn resolve_default_model(&self) -> Result<Option<ModelRef>, AppError> {
        Ok(self
            .state
            .services()
            .providers
            .resolve_default_model_selection(&self.state.resolution().default_selection)?)
    }

    pub(crate) fn plugin_manager(&self) -> Arc<PluginHost> {
        Arc::clone(&self.state.services().plugins)
    }

    /// All execution/session owners must retire before final host draining.
    /// Reload itself keeps using the lease-aware generation guards.
    pub(crate) async fn shutdown_plugins(
        &self,
    ) -> Result<(), agena_plugin_host::PluginShutdownReport> {
        self.plugin_shutdown.shutdown_and_wait().await
    }

    pub(crate) fn session_manager(&self) -> Option<Arc<SessionManager>> {
        self.state
            .services()
            .session_manager
            .as_ref()
            .map(Arc::clone)
    }

    pub(crate) fn watch_paths(&self) -> &[PathBuf] {
        self.state.tasks().watch_paths().as_slice()
    }

    pub(crate) fn reload_enabled(&self) -> bool {
        self.state.tasks().scheduling().reload_enabled
    }

    pub(crate) fn reload_poll_interval(&self) -> Duration {
        self.state.tasks().scheduling().reload_poll_interval
    }

    pub(crate) fn session_gc_enabled(&self) -> bool {
        self.state.tasks().scheduling().session_gc_enabled
    }

    pub(crate) fn session_gc_interval(&self) -> Duration {
        self.state.tasks().scheduling().session_gc_interval
    }
}

impl fmt::Debug for RuntimeSnapshot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeSnapshot")
            .field("generation", &self.state.metadata().generation())
            .field("loaded_at", &self.state.metadata().loaded_at())
            .field("config_path", &self.resolution_meta.config_path)
            .field(
                "provider_count",
                &self.state.services().providers.provider_ids().len(),
            )
            .field(
                "plugin_count",
                &self.state.services().plugins.plugins().len(),
            )
            .field(
                "session_manager",
                &self.state.services().session_manager.is_some(),
            )
            .finish()
    }
}

#[cfg(test)]
mod global_plugin_tests {
    use super::*;
    use agena_plugin_host::sdk::host_api::HostClient;

    #[test]
    fn legacy_monitor_profiles_resolve_without_loading_the_retired_plugin() {
        let configured = serde_json::from_value(serde_json::json!({
            "active_profiles": ["legacy-monitor"],
            "profiles": {
                "legacy-monitor": {
                    "plugins": {"agena.monitor": {"action": "patch", "enabled": true}}
                }
            }
        }))
        .unwrap();

        let plugins = resolve_bundled_plugins(configured).unwrap();
        assert!(!plugins.list.contains_key("agena.monitor"));
        assert!(plugins.list.contains_key("agena.shell"));
    }

    #[test]
    fn legacy_browser_profile_keeps_supported_settings() {
        let configured = serde_json::from_value(serde_json::json!({
            "active_profiles": ["legacy-browser"],
            "profiles": {
                "legacy-browser": {
                    "plugins": {
                        "agena.web": {
                            "action": "patch",
                            "settings_patch": {
                                "browser": {
                                    "interaction_backend": "playwright",
                                    "enabled": true,
                                    "capture_console_text": true
                                }
                            }
                        }
                    }
                }
            }
        }))
        .unwrap();

        let plugins = resolve_bundled_plugins(configured).unwrap();
        assert_eq!(
            plugins.list["agena.web"].settings,
            serde_json::json!({"browser": {"enabled": true}}),
        );
        assert_eq!(
            plugins.list["agena.browser"].settings,
            serde_json::json!({"capture_console_text": true}),
        );
    }

    #[tokio::test]
    async fn global_and_project_plugin_hosts_and_mcp_config_are_isolated() {
        let root =
            std::env::temp_dir().join(format!("agena-plugin-scope-{}", uuid::Uuid::new_v4()));
        let project = root.join("project");
        std::fs::create_dir_all(project.join(".agena")).unwrap();
        let config_path = root.join("agena.json");
        std::fs::write(&config_path, serde_json::to_vec(&serde_json::json!({
            "providers": {"relay": {
                "auth": {"method": "core.api_key"},
                "adapters": {"openai_responses": {"enabled": true}}
            }},
            "plugins": {"list": {
                "agena.plan": {"enabled": false, "package": {"kind": "static"}},
                "agena.mcp": {"package": {"kind": "static"}, "settings": {"servers": {
                    "global-marker": {"transport": "stdio", "process": {"command": "global-mcp"}}
                }}}
            }}
        })).unwrap()).unwrap();
        std::fs::write(project.join(".agena/agena.json"), serde_json::to_vec(&serde_json::json!({
            "plugins": {"list": {
                "agena.plan": {"enabled": true, "package": {"kind": "static"}},
                "agena.mcp": {"package": {"kind": "static"}, "settings": {"servers": {
                    "project-marker": {"transport": "stdio", "process": {"command": "project-mcp"}}
                }}}
            }}
        })).unwrap()).unwrap();
        let loader = ConfigLoader::default();
        let request = LoadConfigRequest {
            config_path: Some(config_path),
            workspace_root: Some(project.clone()),
            overrides: vec![
                "providers.relay.auth.config.inline_api_key=private-relay-key"
                    .parse()
                    .unwrap(),
            ],
        };
        let mut global = loader.load_global(&request).unwrap();
        let mut merged = loader.load(&request).unwrap();
        for resolution in [&mut global, &mut merged] {
            resolution.config.plugins =
                resolve_bundled_plugins(resolution.config.plugins.clone()).unwrap();
        }
        let global_mcp =
            agena_runtime_config::mcp_config_from_plugins(&global.config.plugins).unwrap();
        let project_mcp =
            agena_runtime_config::mcp_config_from_plugins(&merged.config.plugins).unwrap();
        assert!(global_mcp.servers.contains_key("global-marker"));
        assert!(!global_mcp.servers.contains_key("project-marker"));
        assert!(project_mcp.servers.contains_key("project-marker"));
        let global_client =
            super::super::host_client::RuntimeHostClient::candidate(1, &global).unwrap();
        let project_client =
            super::super::host_client::RuntimeHostClient::candidate(1, &merged).unwrap();
        let secret_path = "config.providers.relay.auth.config.inline_api_key".to_owned();
        for client in [&global_client, &project_client] {
            assert_eq!(
                client.read_config(Some(secret_path.clone())).await.unwrap(),
                agena_provider::REDACTED_CONFIG_VALUE
            );
            assert_eq!(
                client
                    .config_value()
                    .pointer("/config/providers/relay/auth/config/inline_api_key"),
                Some(&serde_json::Value::String(
                    agena_provider::REDACTED_CONFIG_VALUE.into()
                ))
            );
        }
        let global_config = global_client.read_config(None).await.unwrap().to_string();
        let project_config = project_client.read_config(None).await.unwrap().to_string();
        assert!(global_config.contains("global-marker"));
        assert!(!global_config.contains("project-marker"));
        assert!(project_config.contains("project-marker"));
        // Keep the host fixture focused on a single bundled marker; unrelated
        // plugins may consult process-wide configuration during initialization.
        global
            .config
            .plugins
            .list
            .retain(|id, _| id == "agena.plan");
        merged
            .config
            .plugins
            .list
            .retain(|id, _| id == "agena.plan");
        let callback = super::super::callback_server::PluginCallbackServer::start()
            .await
            .unwrap();
        let global_host = build_plugin_services(
            agena_runtime::PluginCompositionInputs {
                sandbox_enabled: true,
                plugin_config: global.config.plugins,
                workspace_root: &root,
                previous_host: None,
                previous_config: None,
                mcp_manager: None,
                callback_base_url: callback.base_url.clone(),
                callback_dispatcher: callback.dispatcher.clone(),
                host_client: global_client,
            },
            None,
            BrowserSessionPool::default(),
            DesktopWindowPool::default(),
        )
        .await
        .unwrap();
        let project_host = build_plugin_services(
            agena_runtime::PluginCompositionInputs {
                sandbox_enabled: true,
                plugin_config: merged.config.plugins,
                workspace_root: &project,
                previous_host: None,
                previous_config: None,
                mcp_manager: None,
                callback_base_url: callback.base_url.clone(),
                callback_dispatcher: callback.dispatcher.clone(),
                host_client: project_client,
            },
            None,
            BrowserSessionPool::default(),
            DesktopWindowPool::default(),
        )
        .await
        .unwrap();
        assert!(!Arc::ptr_eq(&global_host, &project_host));
        assert!(
            !global_host
                .plugins()
                .iter()
                .any(|plugin| plugin.key().to_string() == "agena.plan")
        );
        assert!(
            project_host
                .plugins()
                .iter()
                .any(|plugin| plugin.key().to_string() == "agena.plan")
        );
        global_host.shutdown_report().await;
        project_host.shutdown_report().await;
        let _ = std::fs::remove_dir_all(root);
    }
}
