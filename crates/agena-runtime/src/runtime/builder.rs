#![allow(unused_imports)]

use std::{collections::HashMap, path::Path, sync::Arc, time::Duration};

use agena_plugin_sdk::CommandTarget;
use agena_provider::{
    CredentialIssuer, OpenAiResponsesBackendConfig, ProviderClientIdentityProfile,
    ProviderClientVersions,
};
use agena_runtime_config::ConfigEnvironment;
use agena_runtime_provider::{
    ProviderClientVersionFamilies, ProviderClientVersionUpdates,
    fetch_latest_provider_client_versions_for,
};
use agena_storage::MemoryStore;
use tokio_util::sync::CancellationToken;

use crate::{
    AppError,
    authorization::ExecutionPrincipal,
    config::{ConfigLoader, LoadConfigRequest, ProcessEnvironment},
    permission::{PermissionPolicy, ToolPermissionPolicy},
    session::SessionManager,
    tool::ToolExecutor,
};

use agena_runtime::{
    ProviderAdapterDefinition, ProviderApiAuthConfig, ProviderAuthConfig, ResolvedProviderConfig,
    RuntimeBackgroundTask, RuntimeBackgroundTaskControlError, RuntimeBackgroundTaskKind,
    RuntimeBackgroundTaskOrigin, RuntimeBackgroundTaskOutcome, RuntimeBackgroundTaskSpec,
    RuntimeBackgroundTaskStart, RuntimeCompositionConfig, RuntimeControlState, RuntimeReloadCause,
    RuntimeReloadReport, TaskControl,
};

use super::{RuntimeSnapshot, reload};

mod auth;
use auth::*;
mod provider_catalog;
use provider_catalog::*;

const PROVIDER_CLIENT_VERSION_REFRESH_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

type BoxedRuntimeTaskFuture = std::pin::Pin<
    Box<dyn std::future::Future<Output = Result<RuntimeBackgroundTaskOutcome, AppError>> + Send>,
>;
type BoxedRuntimeTaskFactory = Box<dyn FnOnce(CancellationToken) -> BoxedRuntimeTaskFuture + Send>;
const PROVIDER_CLIENT_VERSION_SETTINGS_POLL_INTERVAL: Duration = Duration::from_secs(5 * 60);
const PROVIDER_CLIENT_VERSION_RETRY_BASE: Duration = Duration::from_secs(5 * 60);
const PROVIDER_CLIENT_VERSION_RETRY_MAX: Duration = Duration::from_secs(6 * 60 * 60);
const MODEL_CATALOG_REFRESH_CHECK_INTERVAL: Duration = Duration::from_secs(30);

fn provider_client_version_retry_delay(failures: u32) -> Duration {
    let exponent = failures.saturating_sub(1).min(7);
    PROVIDER_CLIENT_VERSION_RETRY_BASE
        .saturating_mul(1_u32 << exponent)
        .min(PROVIDER_CLIENT_VERSION_RETRY_MAX)
}

fn provider_client_version_wait_duration(enabled: bool, until_refresh: Duration) -> Duration {
    if enabled {
        until_refresh.min(PROVIDER_CLIENT_VERSION_SETTINGS_POLL_INTERVAL)
    } else {
        PROVIDER_CLIENT_VERSION_SETTINGS_POLL_INTERVAL
    }
}

fn provider_client_versions_file_opted_in(settings: &serde_json::Value) -> bool {
    settings
        .get("auto_update")
        .and_then(serde_json::Value::as_bool)
        == Some(true)
}

pub(super) fn active_provider_client_version_families<'a>(
    providers: impl IntoIterator<Item = &'a ResolvedProviderConfig>,
) -> ProviderClientVersionFamilies {
    use ProviderClientIdentityProfile::{ClaudeCode, Codex, GeminiCli};

    let mut families = ProviderClientVersionFamilies::default();
    for provider in providers.into_iter().filter(|provider| provider.enabled) {
        families.codex |= matches!(
            &provider.auth,
            ProviderAuthConfig::Credential(config) if config.issuer() == CredentialIssuer::OpenaiChatgpt
        );
        for adapter in provider.adapters.values().filter(|adapter| adapter.enabled) {
            match &adapter.definition {
                ProviderAdapterDefinition::OpenAiResponses(config) => {
                    families.codex |= config.options.backend
                        == OpenAiResponsesBackendConfig::ChatgptCodex
                        || config.client_identity == Some(Codex);
                }
                ProviderAdapterDefinition::OpenAiChatCompletions(config) => {
                    families.codex |= config.client_identity == Some(Codex);
                    families.gemini |= config.client_identity == Some(GeminiCli);
                }
                ProviderAdapterDefinition::Anthropic(config) => {
                    families.claude |= config.client_identity == Some(ClaudeCode);
                }
                ProviderAdapterDefinition::Gemini(config) => {
                    families.gemini |= config.client_identity == Some(GeminiCli);
                }
                _ => {}
            }
        }
    }
    families
}

fn unpinned_provider_client_version_families(
    active: ProviderClientVersionFamilies,
    env: &dyn ConfigEnvironment,
) -> ProviderClientVersionFamilies {
    let pinned = |key| env.var(key).is_some_and(|value| !value.trim().is_empty());
    ProviderClientVersionFamilies {
        codex: active.codex && !pinned("AGENA_CODEX_CLIENT_VERSION"),
        claude: active.claude && !pinned("AGENA_CLAUDE_CLIENT_VERSION"),
        gemini: active.gemini && !pinned("AGENA_GEMINI_CLIENT_VERSION"),
    }
}

fn changed_provider_client_versions(
    current: &ProviderClientVersions,
    latest: ProviderClientVersionUpdates,
) -> serde_json::Map<String, serde_json::Value> {
    [
        ("codex", &current.codex, latest.codex),
        ("claude", &current.claude, latest.claude),
        ("gemini", &current.gemini, latest.gemini),
    ]
    .into_iter()
    .filter_map(|(key, current, latest)| {
        latest
            .filter(|version| version != current)
            .map(|version| (key.to_owned(), serde_json::Value::String(version)))
    })
    .collect()
}

#[cfg(test)]
mod provider_client_version_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn background_refresh_requires_an_explicit_opt_in_in_the_current_global_file() {
        assert!(provider_client_versions_file_opted_in(
            &json!({"auto_update": true})
        ));
        for settings in [
            serde_json::Value::Null,
            json!({"codex": "1.0.0"}),
            json!({"auto_update": false}),
            json!({"auto_update": "true"}),
        ] {
            assert!(!provider_client_versions_file_opted_in(&settings));
        }
    }

    #[tokio::test]
    async fn global_provider_settings_drive_refresh_and_studio_discovery() {
        use agena_provider::ProviderCatalog;
        use agena_provider::draft::{ProviderConfigDraft, ProviderDraftAdapterIdentityEdit};

        const CASE_DIR: &str = "AGENA_GLOBAL_PROVIDER_SETTINGS_TEST_DIR";
        // Snapshot composition uses process-wide storage. Run against a private instance and loopback peer.
        let Some(directory) = std::env::var_os(CASE_DIR).map(std::path::PathBuf::from) else {
            let directory = std::env::temp_dir()
                .join(format!("agena-provider-settings-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir(&directory).unwrap();
            let output = tokio::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    concat!(
                        module_path!(),
                        "::global_provider_settings_drive_refresh_and_studio_discovery"
                    )
                    .trim_start_matches("agena_runtime::"),
                    "--nocapture",
                ])
                .env(CASE_DIR, &directory)
                .env("AGENA_DATA_DIR", directory.join("data"))
                .env("NO_PROXY", "127.0.0.1")
                .env("no_proxy", "127.0.0.1")
                .current_dir(&directory)
                .kill_on_drop(true)
                .output();
            let output = tokio::time::timeout(Duration::from_secs(60), output).await;
            std::fs::remove_dir_all(directory).unwrap();
            let output = output
                .expect("isolated provider settings test timed out")
                .unwrap();
            let stdout = String::from_utf8_lossy(&output.stdout);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "{stdout}\n{}",
                String::from_utf8_lossy(&output.stderr)
            );
            return;
        };

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base_url = format!("http://{}", listener.local_addr().unwrap());
        let (tx, mut requests) = tokio::sync::mpsc::channel(1);
        let router = axum::Router::new().route(
            "/v1/models",
            axum::routing::get(move |headers: http::HeaderMap| async move {
                tx.send(headers).await.unwrap();
                axum::Json(json!({"data": [{"id": "peer-model"}]}))
            }),
        );
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });

        let workspace = directory.join("workspace");
        std::fs::create_dir_all(workspace.join(".agena")).unwrap();
        let config_path = directory.join("agena.json");
        let workspace_config_path = workspace.join(".agena/agena.json");
        let mut global = json!({
            "runtime": {"providers": {"client_versions": {"auto_update": true}}},
            "plugins": {"list": {}},
            "providers": {"relay": {
                "auth": {
                    "mode": "api", "subtype": "custom", "base_url": base_url,
                    "api_key": {"kind": "inline", "value": "loopback-only-key"},
                },
                "adapters": {"openai_responses": {
                    "enabled": true, "client_identity": "codex", "user_agent": "global-agent/1",
                    "extra_headers": {"X-Listing-Route": "global"},
                }},
            }},
        });
        for id in agena_bundled_plugins::plugins::sources::bundled_plugin_entries().into_keys() {
            global["plugins"]["list"][id] =
                json!({"enabled": false, "package": {"kind": "static"}});
        }
        let mut project = json!({
            "runtime": {"providers": {"client_versions": {"auto_update": false}}},
            "providers": {"relay": {"adapters": {"openai_responses": {
                "client_identity": "agena", "user_agent": "workspace-agent/1",
                "extra_headers": {"X-Listing-Route": "workspace"},
            }}}},
        });
        std::fs::write(&config_path, global.to_string()).unwrap();
        std::fs::write(&workspace_config_path, project.to_string()).unwrap();
        let runtime = AgenaRuntime::new_with_maintenance(
            RuntimeCompositionConfig {
                load_request: LoadConfigRequest {
                    config_path: Some(config_path.clone()),
                    ..Default::default()
                },
                workspace_root: Some(workspace),
                bootstrap_preflight: None,
                database_url: None,
                database_path: None,
                tracing_reload_handle: None,
            },
            false,
        )
        .await
        .unwrap();
        let snapshot = runtime.current_snapshot();
        assert!(snapshot.provider_client_versions_auto_update());
        let ProviderAdapterDefinition::OpenAiResponses(workspace_adapter) =
            &snapshot.provider_configs()["relay"].adapters["openai_responses"].definition
        else {
            panic!("expected the workspace Responses adapter")
        };
        assert_eq!(
            workspace_adapter.client_identity,
            Some(ProviderClientIdentityProfile::Agena)
        );

        let editor = runtime
            .configured_editor(&agena_domain::ProviderId::new("relay"))
            .unwrap();
        let identity = &editor.adapter_identities["openai_responses"];
        assert_eq!(
            identity.client_identity,
            Some(ProviderClientIdentityProfile::Codex)
        );
        assert_eq!(identity.user_agent.as_deref(), Some("global-agent/1"));
        let mut draft = ProviderConfigDraft::from_configured_editor(editor);
        draft.provider_id = "renamed-relay".to_owned();
        let adapter_ids = ["openai_responses".to_owned()];
        for (edit, expected_user_agent) in [
            (None, "global-agent/1".to_owned()),
            (
                Some(ProviderDraftAdapterIdentityEdit::Custom {
                    user_agent: "  staged-agent/2 ".to_owned(),
                }),
                "staged-agent/2".to_owned(),
            ),
            (
                Some(ProviderDraftAdapterIdentityEdit::Preset {
                    profile: ProviderClientIdentityProfile::Codex,
                }),
                snapshot.client_identity().codex_user_agent(),
            ),
            (
                Some(ProviderDraftAdapterIdentityEdit::Default),
                snapshot.client_identity().agena_user_agent(),
            ),
        ] {
            draft.adapter_identities = edit
                .map(|edit| (adapter_ids[0].clone(), edit))
                .into_iter()
                .collect();
            let request = draft.build_listing_request(&adapter_ids).unwrap();
            let listed = runtime.list_provider_draft_models(request).await.unwrap();
            let adapter = &listed.adapters[0];
            assert!(adapter.failure.is_none(), "{:?}", adapter.failure);
            assert_eq!(adapter.models[0].id.as_ref(), "peer-model");
            let headers = requests.try_recv().unwrap();
            assert_eq!(headers["user-agent"], expected_user_agent);
            assert_eq!(headers["x-listing-route"], "global");
        }

        global["runtime"]["providers"]["client_versions"]
            .as_object_mut()
            .unwrap()
            .remove("auto_update");
        project["runtime"]["providers"]["client_versions"]["auto_update"] = json!(true);
        std::fs::write(config_path, global.to_string()).unwrap();
        std::fs::write(workspace_config_path, project.to_string()).unwrap();
        runtime.reload().await.unwrap();
        assert!(
            !runtime
                .current_snapshot()
                .provider_client_versions_auto_update()
        );
        runtime.shutdown_and_wait().await.unwrap();
        server.abort();
    }

    struct PinnedEnvironment;

    impl ConfigEnvironment for PinnedEnvironment {
        fn var(&self, key: &str) -> Option<String> {
            match key {
                "AGENA_CODEX_CLIENT_VERSION" => Some("1.2.3".into()),
                "AGENA_CLAUDE_CLIENT_VERSION" => Some(" ".into()),
                _ => None,
            }
        }

        fn vars(&self) -> Vec<(String, String)> {
            vec![
                ("AGENA_CODEX_CLIENT_VERSION".into(), "1.2.3".into()),
                ("AGENA_CLAUDE_CLIENT_VERSION".into(), " ".into()),
            ]
        }
    }

    #[test]
    fn background_refresh_selects_active_unpinned_families_from_both_configs() {
        let resolve = |providers| {
            serde_json::from_value::<agena_runtime_config::RawConfig>(
                json!({"providers": providers}),
            )
            .unwrap()
            .resolve()
            .unwrap()
            .providers
        };
        let mut workspace = resolve(json!({
            "claude": {
                "enabled": false,
                "auth": {"mode": "api", "subtype": "custom", "base_url": "https://anthropic.example.test"},
                "adapters": {"anthropic": {"enabled": true, "client_identity": "claude_code"}}
            },
            "google": {
                "auth": {"mode": "api", "subtype": "custom", "base_url": "https://google.example.test"},
                "adapters": {
                    "gemini": {"enabled": true},
                    "openai_chat_completions": {"enabled": false, "capability_family": "gemini", "client_identity": "gemini_cli"}
                }
            }
        }));
        let global = resolve(json!({
            "chatgpt": {
                "auth": {"mode": "credential", "issuer": "openai_chatgpt"},
                "adapters": {"openai_responses": {"enabled": true, "backend": "chatgpt_codex"}}
            }
        }));
        assert_eq!(
            active_provider_client_version_families(workspace.values().chain(global.values())),
            ProviderClientVersionFamilies {
                codex: true,
                ..Default::default()
            },
        );

        workspace.get_mut("claude").unwrap().enabled = true;
        workspace
            .get_mut("google")
            .unwrap()
            .adapters
            .get_mut("openai_chat_completions")
            .unwrap()
            .enabled = true;
        let families =
            active_provider_client_version_families(workspace.values().chain(global.values()));
        assert_eq!(
            unpinned_provider_client_version_families(families, &PinnedEnvironment),
            ProviderClientVersionFamilies {
                codex: false,
                claude: true,
                gemini: true
            },
        );
    }

    #[test]
    fn background_refresh_patches_only_changed_fetched_versions() {
        let current = ProviderClientVersions {
            codex: "1.0.0".into(),
            claude: "2.0.0".into(),
            gemini: "3.0.0".into(),
        };
        let latest = ProviderClientVersionUpdates {
            codex: None,
            claude: Some(current.claude.clone()),
            gemini: Some("3.1.0".into()),
        };
        let changes = changed_provider_client_versions(&current, latest);
        assert_eq!(
            serde_json::Value::Object(changes),
            json!({"gemini": "3.1.0"})
        );
    }
}

/// Compose the concrete Runtime from a schema-neutral process request and
/// return its stable application capability bundle.
pub async fn bootstrap_application_services(
    request: agena_runtime::RuntimeBootstrapRequest,
) -> Result<agena_runtime::RuntimeBootstrapResult, agena_runtime::RuntimeBootstrapError> {
    agena_runtime::ownership_audit::ensure_runtime_bootstrap_allowed()?;
    let automatic_maintenance = request.automatic_maintenance.unwrap_or(true);
    agena_runtime::compose_runtime_bootstrap(request, move |config| async move {
        let runtime = if automatic_maintenance {
            AgenaRuntime::new(config).await
        } else {
            AgenaRuntime::new_with_maintenance(config, false).await
        }
        .map_err(runtime_bootstrap_error)?;
        Ok(agena_runtime::RuntimeBootstrapComposition::new(
            runtime.application_services(),
            runtime.clone() as Arc<dyn agena_runtime::RuntimeBootstrapLifecycle>,
        ))
    })
    .await
}

impl AgenaRuntime {
    /// Runtime-private composition entrypoint. External consumers use the
    /// stable `bootstrap_application_services` capability result instead.
    pub(crate) async fn new(config: RuntimeCompositionConfig) -> Result<Arc<Self>, AppError> {
        Self::new_with_maintenance(config, true).await
    }

    /// Isolated runtime tests can disable automatic maintenance while keeping
    /// ordinary lifecycle admission active.
    pub(super) fn new_with_maintenance(
        config: RuntimeCompositionConfig,
        automatic_maintenance: bool,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Arc<Self>, AppError>> + Send>>
    {
        Box::pin(Self::new_with_maintenance_impl(
            config,
            automatic_maintenance,
        ))
    }

    async fn new_with_maintenance_impl(
        config: RuntimeCompositionConfig,
        automatic_maintenance: bool,
    ) -> Result<Arc<Self>, AppError> {
        let mut config = config;
        let workspace_root = config.resolve_workspace_root()?;
        let RuntimeCompositionConfig {
            load_request,
            database_url,
            database_path,
            tracing_reload_handle,
            bootstrap_preflight: _,
            workspace_root: _,
        } = config;
        let loader = ConfigLoader::new(ProcessEnvironment);
        let database =
            agena_runtime::connect_runtime_database(agena_runtime::DatabaseCompositionInputs {
                database_url,
                database_path,
            })
            .await
            .map_err(runtime_database_error)?;

        // Every durable service shares the owned instance database.
        let scheduler_database = database
            .as_ref()
            .map(|kernel| (kernel.database.clone(), kernel.reader_database.clone()));

        // Publish directly to the bounded signal hub. Its synchronous clock
        // observers see every mutation; slow clients receive an explicit lag.
        let live_signals = Arc::new(agena_runtime::LiveSignalHub::new(256));
        let activity_registry =
            crate::activity::ActivityRegistry::with_signals(live_signals.clone());
        // Background-completion bridge: correlates launched-in-background
        // shell operations with their transcript
        // parts. The manager may not exist yet on a control-only bootstrap;
        // the bridge tolerates `None` and simply never terminalizes parts.
        let background_completion = crate::activity::BackgroundCompletionBridge::new(None);
        let monitor_registry = tokio::runtime::Handle::try_current().ok().map(|handle| {
            let registry = crate::MonitorRegistry::from_handle(handle);
            let bridge = crate::activity::MonitorActivityBridge {
                registry: activity_registry.clone(),
                on_finished: std::sync::Arc::new(std::sync::Mutex::new(Some(std::sync::Arc::new(
                    {
                        let completion = background_completion.clone();
                        move |summary: &agena_domain::ProcessSummary| {
                            completion.complete_shell(summary);
                        }
                    },
                )))),
                on_watch_changed: std::sync::Arc::new(std::sync::Mutex::new(Some(
                    std::sync::Arc::new({
                        let completion = background_completion.clone();
                        move |summary: &agena_domain::ProcessSummary| {
                            completion.update_shell_watch(summary);
                        }
                    }),
                ))),
                on_event: std::sync::Arc::new(std::sync::Mutex::new(Some(std::sync::Arc::new({
                    let completion = background_completion.clone();
                    move |event: &agena_domain::ProcessEvent,
                          summary: &agena_domain::ProcessSummary| {
                        completion.settle_monitor_event(event, summary);
                    }
                })))),
            };
            registry.with_monitor_listener(Arc::new(bridge))
        });
        let monitor_service =
            monitor_registry.map(|registry| Arc::new(registry) as Arc<dyn crate::MonitorService>);
        background_completion.set_monitor(monitor_service.as_ref());

        let initial_snapshot = Arc::new(
            RuntimeSnapshot::build(
                1,
                &loader,
                &load_request,
                workspace_root.as_path(),
                super::SnapshotDatabases {
                    chat: database.clone(),
                    scheduler: scheduler_database.clone(),
                },
                None,
                monitor_service.clone(),
            )
            .await?,
        );

        // Late-bind the session manager now that the snapshot exists; the
        // monitor bridge was assembled before it and only holds the bridge.
        background_completion.set_manager(initial_snapshot.session_manager());

        let runtime = AgenaRuntime {
            shared: Arc::new(AgenaRuntimeShared {
                inner: Arc::new(agena_runtime::RuntimeProcessState::new(
                    loader,
                    load_request,
                    workspace_root,
                    database,
                    scheduler_database,
                    RuntimeControlState::new(initial_snapshot.clone(), tracing_reload_handle),
                )),
                activities: Arc::new(crate::activity::ActivityRuntimeState::new(
                    activity_registry.clone(),
                    monitor_service,
                )),
                live_signals,
                agent_bridge: Arc::new(std::sync::Mutex::new(None)),
                background_completion,
                automatic_maintenance,
                assistant_service: Default::default(),
                session_api_backend: Default::default(),
                application_activation: tokio::sync::Mutex::new(false),
                shutdown_completion: Default::default(),
            }),
        };

        // Project runtime maintenance tasks (marketplace sync, catalog
        // refresh, reload) into the unified activity registry.
        {
            let bridge = Arc::new(crate::activity::RuntimeTaskActivityBridge {
                registry: activity_registry.clone(),
            });
            runtime
                .inner
                .control_state
                .background_tasks()
                .set_listener(bridge);
        }

        // Drain activity records onto the runtime's ephemeral live-signal
        // stream. There is no persisted event bus: the drain emits observer
        // notifications only, never persisted, never replayed.
        let runtime = Arc::new(runtime);
        if let Some(manager) = runtime.session_manager() {
            manager.enable_acp_scope().await?;
        }
        // Finish fallible publication preflight before starting maintenance
        // futures, which intentionally retain runtime handles until shutdown.
        let audit_workspace = runtime.inner.workspace_root.clone();
        crate::blocking::FILE_OPERATIONS
            .run(move || agena_runtime::ownership_audit::record_runtime_ownership(&audit_workspace))
            .await
            .map_err(|error| {
                AppError::Internal(format!("ownership audit worker failed: {error}"))
            })??;

        // The candidate client already serves generation configuration during
        // init. Runtime-dependent operations become available at publication.
        {
            let host_handle = initial_snapshot.plugin_manager().host_handle();
            initial_snapshot.host_client.bind_runtime(&runtime);
            initial_snapshot.global_host_client.bind_runtime(&runtime);
            super::host_client::install_plugin_host_event_publisher(host_handle, &runtime);
        }

        if let (Some(kernel), Some(_)) = (
            runtime.inner.session_kernel.as_ref(),
            runtime.session_manager(),
        ) {
            let assistant = super::assistant::AssistantRuntime::new(
                runtime.downgrade(),
                Arc::new(
                    agena_storage_sqlite::SqliteCompanionRepository::with_reader(
                        kernel.database.clone(),
                        kernel.reader_database.clone(),
                    ),
                ),
                Arc::new(
                    agena_storage_sqlite::SqliteIntegrationRepository::with_reader(
                        kernel.database.clone(),
                        kernel.reader_database.clone(),
                    ),
                ),
            );
            let _ = runtime.assistant_service.set(assistant.clone());
        }

        runtime.apply_tracing_filter(initial_snapshot.tracing_config());
        // Opening the session kernel reconciles abandoned native attempts
        // before the initial snapshot and its readers are published.
        agena_runtime::install_plugin_host(initial_snapshot.plugin_manager());
        agena_runtime::install_global_plugin_host(initial_snapshot.global_plugin_manager());
        Ok(runtime)
    }

    /// Background recovery for everything a prior process left in flight.
    ///
    /// Abandoned session runs are already reconciled in-line before
    /// publication; what is left is the notification handoffs — the durable
    /// delivery table is authoritative there — which may proceed without
    /// delaying runtime bootstrap.
    fn spawn_background_delivery_recovery(&self) {
        let Some(manager) = self.current_snapshot().session_manager() else {
            return;
        };
        tokio::spawn(async move {
            if let Err(error) = manager.reconcile_background_agents(64).await {
                tracing::warn!(
                    target: "agena_background",
                    %error,
                    "startup agent reconciliation failed"
                );
            }
            if let Err(error) = manager.recover_background_deliveries(64).await {
                tracing::warn!(
                    target: "agena_background",
                    %error,
                    "startup background delivery recovery failed"
                );
            }
        });
    }

    /// Project agent configuration changes with bounded replay.
    fn spawn_agent_activity_bridge(&self) {
        let mut slot = self
            .agent_bridge
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if slot.is_some() {
            return;
        }
        let Some(manager) = self.session_manager() else {
            return;
        };
        let registry = self.activities.registry.clone();
        let control = self.task_control_handle();
        *slot = Some(tokio::spawn(async move {
            let kernel = manager.session_kernel();
            loop {
                let mut watch = match kernel.reader.watch_all(None) {
                    Ok(watch) => watch,
                    Err(_) => break,
                };
                let mut before = None;
                loop {
                    let page = match kernel
                        .reader
                        .query_summaries(agena_storage::kernel::SummaryQuery {
                            agents_only: true,
                            before,
                            limit: 128,
                            ..Default::default()
                        })
                        .await
                    {
                        Ok(page) => page,
                        Err(error) => {
                            tracing::warn!(%error,"agent activity refresh failed");
                            break;
                        }
                    };
                    for meta in &page.sessions {
                        if let Ok(config) = kernel.reader.configuration(meta.id).await {
                            crate::activity::upsert_agent_activity_from_meta(
                                &registry, meta, &config,
                            );
                        }
                    }
                    if !page.has_more {
                        break;
                    }
                    before = page.next;
                }
                loop {
                    let changed = tokio::select! {_ =control.cancelled()=>return,changed=watch.recv()=>changed};
                    let change = match changed {
                        Ok(change) => change,
                        Err(agena_storage::kernel::WatchError::Reset { .. }) => break,
                        Err(_) => return,
                    };
                    if let (Ok(meta), Ok(config)) = (
                        kernel.reader.summary(change.session).await,
                        kernel.reader.configuration(change.session).await,
                    ) {
                        crate::activity::upsert_agent_activity_from_meta(&registry, &meta, &config);
                    }
                }
            }
        }));
    }

    /// Publish just the changed cron descriptor. Install before admission so
    /// startup recovery cannot finish without advancing the resource clocks.
    fn start_scheduler_activity_bridge(&self) {
        let Some(scheduler) = self
            .current_snapshot()
            .session_manager()
            .and_then(|manager| manager.tool_executor().scheduler().cloned())
        else {
            return;
        };
        let registry = self.activities.registry.clone();
        scheduler.set_change_observer(Arc::new(move |change| {
            let (job, removed) = match change {
                agena_scheduler::SchedulerChange::Upsert(job) => (job, false),
                agena_scheduler::SchedulerChange::Removed(job) => (job, true),
            };
            let activity = scheduled_job_activity(job.clone(), cron_source_part_id(job));
            if removed {
                registry.dismiss_projected(activity);
            } else {
                registry.upsert(activity);
            }
        }));
        scheduler.start();
    }
}

fn scheduled_job_activity(
    job: agena_scheduler::ScheduledJob,
    source_part_id: Option<i64>,
) -> agena_domain::BackgroundActivity {
    use agena_domain::{BackgroundActivity, BackgroundActivityKind, BackgroundActivityStatus};

    let (title, description) = match &job.kind {
        agena_scheduler::JobKind::Cron { expression, .. } => (
            format!("Cron · {expression} · {}", job.cron_timezone()),
            job.prompt.clone(),
        ),
        agena_scheduler::JobKind::Once { at } => (
            format!("Scheduled wake · {}", at.to_rfc3339()),
            job.prompt.clone(),
        ),
    };
    let status = if job.completed {
        match job.last_run.as_ref().map(|run| run.status) {
            Some(agena_scheduler::JobRunStatus::Failed) => BackgroundActivityStatus::Failed,
            _ => BackgroundActivityStatus::Succeeded,
        }
    } else if job.paused {
        BackgroundActivityStatus::Paused
    } else if job.pending_delivery.is_some() && job.retry_at.is_none() {
        BackgroundActivityStatus::Running
    } else {
        BackgroundActivityStatus::Waiting
    };
    let failure = job
        .last_run
        .as_ref()
        .and_then(|run| run.failure.as_ref())
        .map(Into::into);
    BackgroundActivity {
        id: format!("cron_{}", job.id),
        kind: BackgroundActivityKind::Cron,
        status,
        title,
        description,
        command: None,
        workdir: None,
        session_id: job.owner_session_id,
        parent_session_id: None,
        operation_id: None,
        source_part_id,
        created_at_ms: job.created_at.timestamp_millis(),
        started_at_ms: job.created_at.timestamp_millis(),
        finished_at_ms: job.completed.then(|| {
            job.last_run.as_ref().map_or_else(
                || job.created_at.timestamp_millis(),
                |run| run.finished_at.timestamp_millis(),
            )
        }),
        next_event_at_ms: if status == BackgroundActivityStatus::Running {
            None
        } else {
            job.retry_at
                .or(job.next_fire_at)
                .map(|time| time.timestamp_millis())
        },
        exit_code: None,
        message: job.paused.then_some("Paused".to_owned()),
        failure,
        last_seq: 0,
        has_more: false,
        dropped_lines: 0,
        cancellable: status.is_active(),
        dismissible: status.is_terminal(),
    }
}

fn cron_source_part_id(job: &agena_scheduler::ScheduledJob) -> Option<i64> {
    job.launch_provenance
        .map(|provenance| provenance.tool_part_id)
}

struct BrowserOperatorNetwork {
    manager: std::sync::Weak<SessionManager>,
    session_id: i64,
}

#[async_trait::async_trait]
impl agena_plugin_sdk::browser::BrowserNetworkAuthority for BrowserOperatorNetwork {
    async fn require(
        &self,
        target: &str,
        addresses: &[std::net::SocketAddr],
    ) -> agena_plugin_sdk::error::Result<()> {
        use agena_plugin_sdk::{PluginError, PluginErrorKind, host_api::SESSION_SCOPED_CALL_ID};

        let denied = || {
            PluginError::from_kind(
                PluginErrorKind::PolicyDenied,
                "The session's network policy does not authorize this browser request",
            )
        };
        let manager = self.manager.upgrade().ok_or_else(denied)?;
        if addresses.is_empty() {
            return manager
                .require_host_network_permission(
                    self.session_id,
                    SESSION_SCOPED_CALL_ID,
                    target.to_owned(),
                )
                .await
                .map_err(|_| denied());
        }
        let (executor, _) = manager
            .host_callback_executor(Some(self.session_id), None)
            .await
            .map_err(|_| denied())?;
        let policy = executor.sandbox_permission_snapshot();
        let target = target.parse().map_err(|_| denied())?;
        for address in addresses {
            let resolved = address.to_string().parse().map_err(|_| denied())?;
            if !matches!(
                policy.authorize_resolved_network_address(&target, &resolved),
                agena_domain::PermissionDecision::Allow
            ) {
                return Err(denied());
            }
        }
        Ok(())
    }
}

impl agena_runtime::ModelCatalogRuntimeService for AgenaRuntime {
    fn model_catalog_response(&self) -> agena_provider::ModelCatalogResponse {
        self.current_snapshot().model_catalog_response()
    }

    fn model_catalog_refresh_active(&self) -> bool {
        AgenaRuntime::model_catalog_refresh_active(self)
    }

    fn start_model_catalog_refresh(
        &self,
        origin: agena_runtime::RuntimeBackgroundTaskOrigin,
    ) -> Result<
        agena_runtime::RuntimeBackgroundTaskStart,
        agena_runtime::RuntimeBackgroundTaskControlError,
    > {
        AgenaRuntime::start_model_catalog_refresh(self, origin)
    }
}

#[async_trait::async_trait]
impl agena_runtime::PluginRuntimeService for AgenaRuntime {
    fn plugin_statuses(&self) -> Vec<agena_plugin_host::status::PluginStatus> {
        self.current_snapshot().plugin_manager().plugin_statuses()
    }

    fn plugin_status(&self, plugin_id: &str) -> Option<agena_plugin_host::status::PluginStatus> {
        self.current_snapshot()
            .plugin_manager()
            .plugin_status(plugin_id)
    }

    fn plugin_surface_catalog(&self) -> agena_plugin_host::PluginSurfaceCatalog {
        self.current_snapshot().plugin_manager().surface_catalog()
    }

    fn plugin_architecture_catalog(&self) -> agena_plugin_host::PluginArchitectureCatalog {
        self.current_snapshot()
            .plugin_manager()
            .architecture_catalog()
    }

    fn plugin_web_asset(
        &self,
        plugin_id: &str,
        revision: &str,
        path: &str,
    ) -> Result<agena_plugin_host::PluginWebAsset, agena_plugin_host::PluginWebError> {
        self.current_snapshot()
            .plugin_manager()
            .web_asset(plugin_id, revision, path)
    }

    fn plugin_web_settings_inspect(
        &self,
        plugin_id: &str,
        page_id: &str,
        generation: &str,
    ) -> Result<agena_plugin_host::PluginInspect, agena_plugin_host::PluginWebError> {
        self.current_snapshot()
            .plugin_manager()
            .web_settings_inspect(plugin_id, page_id, generation)
    }

    async fn invoke_plugin_web_command(
        &self,
        plugin_id: &str,
        page_id: &str,
        generation: &str,
        input: agena_plugin_host::sdk::CommandInvokeInput,
        session_kind: Option<agena_plugin_host::sdk::SessionKind>,
    ) -> Result<agena_plugin_host::sdk::CommandResult, agena_plugin_host::PluginWebError> {
        let host = self.current_snapshot().plugin_manager();
        host.invoke_web_command(plugin_id, page_id, generation, input, session_kind)
            .await
    }

    fn permission_tool_catalog(&self) -> Vec<agena_runtime::RuntimePluginToolCatalogItem> {
        let mut tools = self
            .current_snapshot()
            .plugin_manager()
            .registered_tools()
            .into_iter()
            .map(|tool| {
                let mut tags = tool
                    .effective_tags()
                    .into_iter()
                    .map(|tag| tag.as_ref().to_string())
                    .collect::<Vec<_>>();
                tags.sort();
                tags.dedup();
                let summary_translations = tool
                    .definition()
                    .docs
                    .translations
                    .iter()
                    .filter_map(|(locale, translation)| {
                        translation
                            .summary
                            .as_deref()
                            .map(str::trim)
                            .filter(|value| !value.is_empty())
                            .map(|value| (locale.clone(), value.to_owned()))
                    })
                    .collect::<std::collections::BTreeMap<_, _>>();
                agena_runtime::RuntimePluginToolCatalogItem {
                    name: tool.canonical_name(),
                    summary: tool.summary_text().unwrap_or_default().to_string(),
                    summary_translations,
                    tags,
                }
            })
            .collect::<Vec<_>>();
        tools.sort_by(|left, right| left.name.cmp(&right.name));
        tools.dedup_by(|left, right| left.name == right.name);
        tools
    }

    fn display_contributions(&self) -> Vec<agena_plugin_host::HostDisplayContribution> {
        self.current_snapshot()
            .plugin_manager()
            .display_contributions()
    }

    fn host_notifications(&self) -> Vec<agena_plugin_host::HostNotification> {
        self.current_snapshot()
            .plugin_manager()
            .host_notifications()
    }

    fn theme_palettes(&self) -> Vec<agena_plugin_host::HostThemePalette> {
        self.current_snapshot().plugin_manager().theme_palettes()
    }

    fn command_catalog(&self) -> Vec<agena_plugin_host::CommandCatalogItem> {
        self.current_snapshot().plugin_manager().command_catalog()
    }

    fn tool_registry_generation(&self) -> u64 {
        self.current_snapshot()
            .plugin_manager()
            .tool_registry_generation()
    }

    fn projection_generation(&self) -> (u64, u64) {
        let snapshot = self.current_snapshot();
        (
            snapshot.generation(),
            snapshot.plugin_manager().tool_registry_generation(),
        )
    }

    fn tool_registry_events_since(
        &self,
        after_generation: Option<u64>,
        limit: usize,
    ) -> Vec<agena_plugin_host::sdk::host_api::ToolRegistryChangedEvent> {
        self.current_snapshot()
            .plugin_manager()
            .tool_registry_events_since(after_generation, limit)
    }

    fn plugin_inspect(&self, plugin_id: &str) -> Option<agena_plugin_host::PluginInspect> {
        self.current_snapshot()
            .plugin_manager()
            .plugin_inspect(plugin_id)
    }

    fn plugin_logs(
        &self,
        plugin_id: &str,
        after_seq: Option<u64>,
        limit: usize,
    ) -> Vec<agena_plugin_host::PluginLogRecord> {
        self.current_snapshot()
            .plugin_manager()
            .plugin_logs(plugin_id, after_seq, limit)
    }

    fn resolve_plugin_tool(
        &self,
        plugin_id: Option<&str>,
        tool_name: &str,
    ) -> Option<agena_runtime::PluginToolDescriptor> {
        let host = self.current_snapshot().plugin_manager();
        let entry = match plugin_id {
            Some(plugin_id) => host.resolve_registered_tool_for_plugin_tool(plugin_id, tool_name),
            None => host.lookup_tool_for_name(tool_name),
        }?;
        Some(agena_runtime::PluginToolDescriptor {
            canonical_name: entry.canonical_name(),
            plugin_full_name: entry.plugin_full_name(),
            plugin_id: entry.plugin_key().clone(),
        })
    }

    async fn invoke_plugin_command(
        &self,
        plugin_id: &str,
        input: agena_plugin_host::sdk::CommandInvokeInput,
    ) -> Result<agena_plugin_host::sdk::CommandResult, String> {
        let host = self.current_snapshot().plugin_manager();
        host.invoke_plugin_command_async(plugin_id, input)
            .await
            .map_err(|error| {
                agena_failure::diagnostic::format_error_chain_with_context(
                    format!("plugin operation `{plugin_id}` failed"),
                    &error,
                )
            })
    }

    async fn plugin_rpc(
        &self,
        plugin_id: &str,
        callback_token: Option<String>,
        request: agena_plugin_host::sdk::rpc::Request,
    ) -> Result<agena_plugin_host::sdk::rpc::Response, agena_runtime::PluginRuntimeRpcError> {
        agena_runtime::dispatch_plugin_rpc(
            self.current_snapshot().plugin_manager(),
            plugin_id,
            callback_token,
            request,
        )
        .await
    }
}

#[async_trait::async_trait]
impl agena_runtime::RuntimeToolExecutionService for AgenaRuntime {
    async fn available_runtime_tools(&self) -> Vec<agena_runtime::RuntimeToolDescriptor> {
        let tools = self
            .runtime_tool_executor()
            .available_execution_tools_async()
            .await;
        let names = crate::tool::execution_tool_names(&tools);
        tools
            .into_iter()
            .zip(names)
            .map(|(tool, name)| {
                let tags = tool.effective_tags();
                let interactive = agena_plugin_host::sdk::ToolTag::is_interactive(&tags);
                let read_only = agena_plugin_host::sdk::ToolTag::is_read_only(&tags);
                let open_world = tags.iter().any(|tag| {
                    matches!(
                        tag,
                        agena_plugin_host::sdk::ToolTag::Network
                            | agena_plugin_host::sdk::ToolTag::Fetch
                    )
                });
                let output_schema = tool.output_schema();
                let output_schema = (!output_schema.is_null()).then_some(output_schema);
                agena_runtime::RuntimeToolDescriptor {
                    name,
                    canonical_name: tool.canonical_name(),
                    summary: tool.summary_text().map(ToOwned::to_owned),
                    before_help: tool.before_help_text().map(ToOwned::to_owned),
                    help: tool.help_text().map(ToOwned::to_owned),
                    after_help: tool.after_help_text().map(ToOwned::to_owned),
                    tags: tags.iter().map(ToString::to_string).collect(),
                    input_schema: tool.input_schema(),
                    output_schema,
                    interactive,
                    read_only,
                    destructive: tags.iter().any(|tag| {
                        matches!(
                            tag,
                            agena_plugin_host::sdk::ToolTag::Shell
                                | agena_plugin_host::sdk::ToolTag::Mutate
                                | agena_plugin_host::sdk::ToolTag::Execute
                        )
                    }),
                    open_world,
                    agent: agena_plugin_host::sdk::ToolTag::is_agent(&tags),
                    plugin_id: tool.plugin_full_name(),
                }
            })
            .collect()
    }

    async fn execute_runtime_tool(
        &self,
        invocation: &agena_domain::ToolInvocation,
        call_id: i64,
    ) -> Result<agena_runtime::SessionToolExecutionOutcome, agena_runtime::RuntimeToolExecutionError>
    {
        self.execute_runtime_tool_with_sandbox(invocation, call_id, true)
            .await
    }

    async fn execute_runtime_tool_with_sandbox(
        &self,
        invocation: &agena_domain::ToolInvocation,
        call_id: i64,
        sandbox_enabled: bool,
    ) -> Result<agena_runtime::SessionToolExecutionOutcome, agena_runtime::RuntimeToolExecutionError>
    {
        let manager = self.current_snapshot().session_manager().ok_or_else(|| {
            agena_runtime::RuntimeToolExecutionError::new(
                "session manager is unavailable for authorization",
            )
        })?;
        manager
            .execute_unscoped_tool_with_sandbox(invocation.clone(), call_id, sandbox_enabled)
            .await
            .map_err(|error| agena_runtime::RuntimeToolExecutionError::from_error(&error))
    }

    async fn session_tool_catalog(
        &self,
        session_id: i64,
    ) -> Result<serde_json::Value, agena_runtime::RuntimeToolExecutionError> {
        let manager = self.current_snapshot().session_manager().ok_or_else(|| {
            agena_runtime::RuntimeToolExecutionError::new(
                "session manager is unavailable for tool catalog",
            )
        })?;
        let catalog = manager
            .session_tool_catalog(session_id)
            .await
            .map_err(map_session_cli_error)?;
        serde_json::to_value(catalog)
            .map_err(|error| agena_runtime::RuntimeToolExecutionError::from_error(&error))
    }

    async fn invoke_session_cli_tool(
        &self,
        session_id: i64,
        tool: &str,
        input: serde_json::Value,
    ) -> Result<agena_tool::ToolExecutionSummary, agena_runtime::RuntimeToolExecutionError> {
        let manager = self.current_snapshot().session_manager().ok_or_else(|| {
            agena_runtime::RuntimeToolExecutionError::new(
                "session manager is unavailable for tool execution",
            )
        })?;
        manager
            .invoke_session_cli_tool(session_id, tool, input)
            .await
            .map_err(map_session_cli_error)
    }

    async fn render_tool_result(
        &self,
        invocation: &agena_domain::ToolInvocation,
        output: &agena_domain::RawOutput,
    ) -> agena_runtime::RuntimeToolResultProjection {
        let rendered = self
            .runtime_tool_executor()
            .render_tool_result(invocation, output)
            .await;
        let human = rendered.human.unwrap_or_default();
        agena_runtime::RuntimeToolResultProjection {
            model: rendered.model.unwrap_or_default(),
            human: agena_runtime::RuntimeToolHumanPresentation {
                title: human.title,
                summary: human.summary,
                blocks: human.blocks,
            },
        }
    }
}

fn map_session_cli_error(error: crate::AppError) -> agena_runtime::RuntimeToolExecutionError {
    use agena_runtime::{RuntimeToolExecutionError as Err, RuntimeToolExecutionErrorKind as Kind};
    match error {
        crate::AppError::PolicyDenied(denial) => Err::with_kind(Kind::Denied, denial.reason),
        crate::AppError::UserDeclined(decline) => Err::with_kind(
            Kind::Denied,
            decline
                .reason
                .unwrap_or_else(|| "Permission request was declined by the user.".to_owned()),
        ),
        crate::AppError::CapabilityUnavailable(unavailable) => {
            Err::with_kind(Kind::Unsupported, unavailable.reason)
        }
        crate::AppError::ToolUnavailable(unavailable) => {
            Err::with_kind(Kind::InvalidInput, unavailable.reason)
        }
        crate::AppError::NotFound(message) => Err::with_kind(Kind::NotFound, message),
        crate::AppError::Tool(tool_err) => {
            let plugin_err = (*tool_err).into_plugin_error();
            let message = if plugin_err.failure.user.fallback.trim().is_empty() {
                plugin_err.to_string()
            } else {
                plugin_err.failure.user.fallback.clone()
            };
            let kind = match plugin_err.kind {
                agena_plugin_host::sdk::PluginErrorKind::PolicyDenied
                | agena_plugin_host::sdk::PluginErrorKind::UserDeclined => Kind::Denied,
                agena_plugin_host::sdk::PluginErrorKind::CapabilityUnavailable => Kind::Unsupported,
                agena_plugin_host::sdk::PluginErrorKind::InvalidParams
                | agena_plugin_host::sdk::PluginErrorKind::ToolUnavailable => Kind::InvalidInput,
                _ => Kind::Failed,
            };
            Err::with_kind(kind, message)
        }
        other => Err::from_error(&other),
    }
}

#[async_trait::async_trait]
impl agena_runtime::RuntimeAuthenticationService for AgenaRuntime {
    fn auth_providers(
        &self,
    ) -> Result<Vec<agena_runtime::RuntimeAuthProvider>, agena_runtime::RuntimeAuthenticationError>
    {
        self.current_snapshot()
            .provider_configs()
            .iter()
            .filter(|(_, resolved)| auth_provider_is_configured(resolved))
            .map(|(provider_id, resolved)| auth_provider_projection(provider_id, resolved))
            .collect()
    }

    fn auth_provider(
        &self,
        provider_id: &str,
    ) -> Result<agena_runtime::RuntimeAuthProvider, agena_runtime::RuntimeAuthenticationError> {
        let resolved = auth_resolved_provider(self, provider_id)?;
        auth_provider_projection(provider_id, &resolved)
    }

    fn set_auth_api_key(
        &self,
        provider_id: &str,
        api_key: String,
    ) -> Result<(), agena_runtime::RuntimeAuthenticationError> {
        let resolved = auth_resolved_provider(self, provider_id)?;
        if !crate::config::provider_supports_api_key_write(&resolved) {
            return Err(auth_bad_request(format!(
                "{provider_id} does not support api key login"
            )));
        }
        auth_manager_for_runtime(self)
            .set_api_key(provider_id, api_key)
            .map_err(auth_internal)
    }

    async fn start_auth_browser(
        &self,
        provider_id: &str,
        kind: agena_runtime::RuntimeAuthLoginKind,
        redirect_uri: String,
    ) -> Result<agena_runtime::RuntimeAuthBrowserStart, agena_runtime::RuntimeAuthenticationError>
    {
        let target = auth_oauth_target(self, provider_id, AuthOAuthPurpose::BrowserLogin)?;
        let manager = auth_manager_for_runtime(self);
        match (kind, target) {
            (
                agena_runtime::RuntimeAuthLoginKind::OpenaiChatgpt,
                crate::config::ProviderOAuthTarget::OpenAi,
            ) => {
                let start = manager
                    .start_openai_browser_login(redirect_uri)
                    .map_err(auth_internal)?;
                Ok(agena_runtime::RuntimeAuthBrowserStart {
                    instance_url: None,
                    authorize_url: start.authorize_url,
                    state: start.state,
                    pkce_verifier: start.pkce_verifier,
                })
            }
            (
                agena_runtime::RuntimeAuthLoginKind::Gitlab,
                crate::config::ProviderOAuthTarget::Gitlab { instance_url },
            ) => {
                let start = manager
                    .start_gitlab_login(instance_url.clone(), redirect_uri)
                    .map_err(auth_internal)?;
                Ok(agena_runtime::RuntimeAuthBrowserStart {
                    instance_url: Some(instance_url),
                    authorize_url: start.authorize_url,
                    state: start.state,
                    pkce_verifier: start.pkce_verifier,
                })
            }
            (kind, _) => Err(auth_bad_request(format!(
                "{provider_id} does not support {} browser login",
                auth_kind_name(kind)
            ))),
        }
    }

    async fn wait_auth_browser_callback(
        &self,
        port: u16,
        expected_state: &str,
        timeout: std::time::Duration,
    ) -> Result<agena_provider::OAuthCallback, agena_runtime::RuntimeAuthenticationError> {
        agena_runtime::wait_for_oauth_callback_async(port, expected_state, timeout)
            .await
            .map_err(|error| {
                agena_runtime::RuntimeAuthenticationError::bad_request(error.to_string())
            })
    }

    async fn finish_auth_browser(
        &self,
        provider_id: &str,
        kind: agena_runtime::RuntimeAuthLoginKind,
        code: String,
        pkce_verifier: String,
        redirect_uri: String,
    ) -> Result<(), agena_runtime::RuntimeAuthenticationError> {
        let target = auth_oauth_target(self, provider_id, AuthOAuthPurpose::BrowserLogin)?;
        let manager = auth_manager_for_runtime(self);
        match (kind, target) {
            (
                agena_runtime::RuntimeAuthLoginKind::OpenaiChatgpt,
                crate::config::ProviderOAuthTarget::OpenAi,
            ) => manager
                .finish_openai_browser_login(provider_id, code, pkce_verifier, redirect_uri)
                .await
                .map(|_| ())
                .map_err(auth_internal),
            (
                agena_runtime::RuntimeAuthLoginKind::Gitlab,
                crate::config::ProviderOAuthTarget::Gitlab { instance_url },
            ) => manager
                .finish_gitlab_login(provider_id, instance_url, code, pkce_verifier, redirect_uri)
                .await
                .map(|_| ())
                .map_err(auth_internal),
            (kind, _) => Err(auth_bad_request(format!(
                "{provider_id} does not support {} browser login",
                auth_kind_name(kind)
            ))),
        }
    }

    async fn start_auth_device(
        &self,
        provider_id: &str,
        kind: agena_runtime::RuntimeAuthLoginKind,
        enterprise_domain: Option<String>,
    ) -> Result<agena_runtime::RuntimeAuthDeviceStart, agena_runtime::RuntimeAuthenticationError>
    {
        let target = auth_device_target(self, provider_id)?;
        let manager = auth_manager_for_runtime(self);
        let start = match (kind, target) {
            (
                agena_runtime::RuntimeAuthLoginKind::OpenaiChatgpt,
                crate::config::ProviderDeviceAuthTarget::OpenAi,
            ) => manager
                .start_openai_headless_login()
                .await
                .map_err(auth_internal)?,
            (
                agena_runtime::RuntimeAuthLoginKind::GithubCopilot,
                crate::config::ProviderDeviceAuthTarget::Copilot,
            ) => manager
                .start_copilot_login(auth_copilot_deployment(enterprise_domain))
                .await
                .map_err(auth_internal)?,
            (kind, _) => {
                return Err(auth_bad_request(format!(
                    "{provider_id} does not support {} device login",
                    auth_kind_name(kind)
                )));
            }
        };
        Ok(agena_runtime::RuntimeAuthDeviceStart {
            verification_url: start.verification_url,
            user_code: start.user_code,
            device_code: start.device_code,
            interval_seconds: start.interval_seconds,
        })
    }

    async fn poll_auth_device(
        &self,
        provider_id: &str,
        kind: agena_runtime::RuntimeAuthLoginKind,
        device_code: String,
        user_code: Option<String>,
        enterprise_domain: Option<String>,
    ) -> Result<bool, agena_runtime::RuntimeAuthenticationError> {
        let target = auth_device_target(self, provider_id)?;
        let manager = auth_manager_for_runtime(self);
        match (kind, target) {
            (
                agena_runtime::RuntimeAuthLoginKind::OpenaiChatgpt,
                crate::config::ProviderDeviceAuthTarget::OpenAi,
            ) => manager
                .poll_openai_headless_login(provider_id, device_code, user_code.unwrap_or_default())
                .await
                .map(|result| result.is_some())
                .map_err(auth_internal),
            (
                agena_runtime::RuntimeAuthLoginKind::GithubCopilot,
                crate::config::ProviderDeviceAuthTarget::Copilot,
            ) => manager
                .poll_copilot_login(
                    provider_id,
                    device_code,
                    auth_copilot_deployment(enterprise_domain),
                )
                .await
                .map(|result| result.is_some())
                .map_err(auth_internal),
            (kind, _) => Err(auth_bad_request(format!(
                "{provider_id} does not support {} device login",
                auth_kind_name(kind)
            ))),
        }
    }

    fn remove_auth_provider(
        &self,
        provider_id: &str,
    ) -> Result<(), agena_runtime::RuntimeAuthenticationError> {
        auth_resolved_provider(self, provider_id)?;
        auth_manager_for_runtime(self)
            .remove(provider_id)
            .map_err(auth_internal)
    }

    async fn refresh_auth_provider(
        &self,
        provider_id: &str,
    ) -> Result<(), agena_runtime::RuntimeAuthenticationError> {
        let target = auth_oauth_target(self, provider_id, AuthOAuthPurpose::CredentialRefresh)?;
        let manager = auth_manager_for_runtime(self);
        match target {
            crate::config::ProviderOAuthTarget::OpenAi => manager
                .refresh_openai_login(provider_id)
                .await
                .map(|_| ())
                .map_err(auth_internal),
            crate::config::ProviderOAuthTarget::Gitlab { instance_url } => manager
                .refresh_gitlab_login(provider_id, instance_url)
                .await
                .map(|_| ())
                .map_err(auth_internal),
        }
    }
}

#[async_trait::async_trait]
impl agena_runtime::RuntimeDraftAuthenticationService for AgenaRuntime {
    fn start_draft_auth_browser(
        &self,
        kind: agena_runtime::RuntimeDraftAuthKind,
        instance_url: Option<String>,
        redirect_uri: String,
    ) -> Result<
        agena_runtime::RuntimeDraftAuthBrowserStart,
        agena_runtime::RuntimeAuthenticationError,
    > {
        match kind {
            agena_runtime::RuntimeDraftAuthKind::OpenaiChatgpt => {
                agena_runtime::start_openai_draft_auth_browser(redirect_uri.as_str())
            }
            agena_runtime::RuntimeDraftAuthKind::Gitlab => {
                let instance_url = instance_url
                    .ok_or_else(|| auth_bad_request("GitLab instance URL is required"))?;
                agena_runtime::start_gitlab_draft_auth_browser(
                    instance_url.as_str(),
                    redirect_uri.as_str(),
                )
            }
            agena_runtime::RuntimeDraftAuthKind::GithubCopilot => Err(auth_bad_request(
                "GitHub Copilot does not support browser draft login",
            )),
        }
    }

    async fn finish_draft_auth_browser(
        &self,
        kind: agena_runtime::RuntimeDraftAuthKind,
        instance_url: Option<String>,
        code: String,
        pkce_verifier: String,
        redirect_uri: String,
    ) -> Result<agena_runtime::RuntimeDraftAuthToken, agena_runtime::RuntimeAuthenticationError>
    {
        match kind {
            agena_runtime::RuntimeDraftAuthKind::OpenaiChatgpt => {
                let user_agent = self.current_snapshot().client_identity().codex_user_agent();
                agena_runtime::finish_openai_draft_auth_browser(
                    user_agent.as_str(),
                    code.as_str(),
                    pkce_verifier.as_str(),
                    redirect_uri.as_str(),
                )
                .await
            }
            agena_runtime::RuntimeDraftAuthKind::Gitlab => {
                let instance_url = instance_url
                    .ok_or_else(|| auth_bad_request("GitLab instance URL is required"))?;
                agena_runtime::finish_gitlab_draft_auth_browser(
                    instance_url.as_str(),
                    code.as_str(),
                    pkce_verifier.as_str(),
                    redirect_uri.as_str(),
                )
                .await
            }
            agena_runtime::RuntimeDraftAuthKind::GithubCopilot => Err(auth_bad_request(
                "GitHub Copilot does not support browser draft login",
            )),
        }
    }

    async fn start_draft_auth_device(
        &self,
        kind: agena_runtime::RuntimeDraftAuthKind,
        enterprise_domain: Option<String>,
    ) -> Result<agena_runtime::RuntimeDraftAuthDeviceStart, agena_runtime::RuntimeAuthenticationError>
    {
        match kind {
            agena_runtime::RuntimeDraftAuthKind::OpenaiChatgpt => {
                let user_agent = self.current_snapshot().client_identity().codex_user_agent();
                agena_runtime::start_openai_draft_auth_device(user_agent.as_str()).await
            }
            agena_runtime::RuntimeDraftAuthKind::GithubCopilot => {
                agena_runtime::start_copilot_draft_auth_device(
                    enterprise_domain.as_deref().unwrap_or("github.com"),
                )
                .await
            }
            agena_runtime::RuntimeDraftAuthKind::Gitlab => Err(auth_bad_request(
                "GitLab does not support device draft login",
            )),
        }
    }

    async fn poll_draft_auth_device(
        &self,
        kind: agena_runtime::RuntimeDraftAuthKind,
        enterprise_domain: Option<String>,
        device_code: String,
        user_code: Option<String>,
    ) -> Result<
        Option<agena_runtime::RuntimeDraftAuthToken>,
        agena_runtime::RuntimeAuthenticationError,
    > {
        match kind {
            agena_runtime::RuntimeDraftAuthKind::OpenaiChatgpt => {
                let user_agent = self.current_snapshot().client_identity().codex_user_agent();
                agena_runtime::poll_openai_draft_auth_device(
                    user_agent.as_str(),
                    device_code.as_str(),
                    user_code.as_deref().unwrap_or_default(),
                )
                .await
            }
            agena_runtime::RuntimeDraftAuthKind::GithubCopilot => {
                agena_runtime::poll_copilot_draft_auth_device(
                    enterprise_domain.as_deref().unwrap_or("github.com"),
                    device_code.as_str(),
                )
                .await
            }
            agena_runtime::RuntimeDraftAuthKind::Gitlab => Err(auth_bad_request(
                "GitLab does not support device draft login",
            )),
        }
    }
}

#[async_trait::async_trait]
impl agena_runtime::RuntimeConfigurationService for AgenaRuntime {
    fn runtime_configuration(
        &self,
    ) -> Result<agena_runtime::RuntimeConfigurationSnapshot, agena_runtime::RuntimeConfigurationError>
    {
        let snapshot = self.current_snapshot();
        let effective_config = snapshot
            .resolved_config_value()
            .map_err(|error| agena_runtime::RuntimeConfigurationError::from_error(&error))?;
        let effective_config = serde_json::to_value(effective_config)
            .map_err(|error| agena_runtime::RuntimeConfigurationError::from_error(&error))?;
        let configuration_document = snapshot
            .config_value()
            .map_err(|error| agena_runtime::RuntimeConfigurationError::from_error(&error))?;
        Ok(agena_runtime::RuntimeConfigurationSnapshot {
            config_path: snapshot.config_path().to_path_buf(),
            config_found: snapshot.config_found(),
            project_config_path: snapshot.project_config_path().to_path_buf(),
            project_config_found: snapshot.project_config_found(),
            applied_layers: snapshot.applied_layer_descriptions(),
            effective_config,
            configuration_document,
        })
    }
}

impl agena_runtime::RuntimeConfigSettingsService for AgenaRuntime {
    fn read_file_settings(
        &self,
        input: agena_runtime::ConfigSettingsGetInput,
    ) -> Result<agena_runtime::ConfigSettingsReadResponse, agena_runtime::RuntimeConfigSettingsError>
    {
        let snapshot = self.current_snapshot();
        agena_runtime_config::read_runtime_layer_setting(
            snapshot.config_path(),
            snapshot.project_config_path(),
            agena_runtime::ConfigSettingsLayer::Global,
            input,
        )
    }

    fn read_project_file_settings(
        &self,
        input: agena_runtime::ConfigSettingsGetInput,
        workspace_root: Option<&std::path::Path>,
    ) -> Result<agena_runtime::ConfigSettingsReadResponse, agena_runtime::RuntimeConfigSettingsError>
    {
        let snapshot = self.current_snapshot();
        let workspace_path = settings_workspace_path(&snapshot, workspace_root)?;
        agena_runtime_config::read_runtime_layer_setting(
            snapshot.config_path(),
            &workspace_path,
            agena_runtime::ConfigSettingsLayer::Workspace,
            input,
        )
    }

    fn list_file_settings(
        &self,
        input: agena_runtime::ConfigSettingsListInput,
    ) -> Result<agena_runtime::ConfigSettingsListResponse, agena_runtime::RuntimeConfigSettingsError>
    {
        agena_runtime::list_runtime_file_settings(
            self.current_snapshot().config_path().to_path_buf(),
            input,
        )
    }

    fn set_file_setting(
        &self,
        input: agena_runtime::ConfigSettingsSetInput,
    ) -> Result<agena_runtime::ConfigSettingsEditResponse, agena_runtime::RuntimeConfigSettingsError>
    {
        let snapshot = self.current_snapshot();
        let validator =
            runtime_settings_schema_validator(&snapshot, snapshot.project_config_path());
        agena_runtime::set_runtime_file_setting(
            snapshot.config_path().to_path_buf(),
            input,
            Some(&validator),
        )
    }

    fn set_project_file_setting(
        &self,
        input: agena_runtime::ConfigSettingsSetInput,
        workspace_root: Option<&std::path::Path>,
    ) -> Result<agena_runtime::ConfigSettingsEditResponse, agena_runtime::RuntimeConfigSettingsError>
    {
        let snapshot = self.current_snapshot();
        let workspace_path = settings_workspace_path(&snapshot, workspace_root)?;
        let validator = runtime_settings_schema_validator(&snapshot, &workspace_path);
        let mut response =
            agena_runtime::set_runtime_file_setting(workspace_path, input, Some(&validator))?;
        response.reload_required &= workspace_root.is_none();
        Ok(response)
    }

    fn patch_file_settings(
        &self,
        input: agena_runtime::ConfigSettingsPatchInput,
    ) -> Result<agena_runtime::ConfigSettingsEditResponse, agena_runtime::RuntimeConfigSettingsError>
    {
        let snapshot = self.current_snapshot();
        let validator =
            runtime_settings_schema_validator(&snapshot, snapshot.project_config_path());
        agena_runtime::patch_runtime_file_settings(
            snapshot.config_path().to_path_buf(),
            input,
            Some(&validator),
        )
    }

    fn delete_file_setting(
        &self,
        input: agena_runtime::ConfigSettingsDeleteInput,
    ) -> Result<agena_runtime::ConfigSettingsEditResponse, agena_runtime::RuntimeConfigSettingsError>
    {
        let snapshot = self.current_snapshot();
        let validator =
            runtime_settings_schema_validator(&snapshot, snapshot.project_config_path());
        agena_runtime::delete_runtime_file_setting(
            snapshot.config_path().to_path_buf(),
            input,
            Some(&validator),
        )
    }

    fn delete_project_file_setting(
        &self,
        input: agena_runtime::ConfigSettingsDeleteInput,
        workspace_root: Option<&std::path::Path>,
    ) -> Result<agena_runtime::ConfigSettingsEditResponse, agena_runtime::RuntimeConfigSettingsError>
    {
        let snapshot = self.current_snapshot();
        let workspace_path = settings_workspace_path(&snapshot, workspace_root)?;
        let validator = runtime_settings_schema_validator(&snapshot, &workspace_path);
        let mut response =
            agena_runtime::delete_runtime_file_setting(workspace_path, input, Some(&validator))?;
        response.reload_required &= workspace_root.is_none();
        Ok(response)
    }

    fn validate_file_settings(
        &self,
        _input: agena_runtime::ConfigSettingsValidateInput,
    ) -> Result<
        agena_runtime::ConfigSettingsValidateResponse,
        agena_runtime::RuntimeConfigSettingsError,
    > {
        let snapshot = self.current_snapshot();
        let validator =
            runtime_settings_schema_validator(&snapshot, snapshot.project_config_path());
        agena_runtime::validate_runtime_file_settings(
            snapshot.config_path().to_path_buf(),
            &validator,
        )
    }
}

fn settings_workspace_path(
    snapshot: &RuntimeSnapshot,
    workspace_root: Option<&std::path::Path>,
) -> Result<std::path::PathBuf, agena_runtime::RuntimeConfigSettingsError> {
    use agena_runtime::RuntimeConfigSettingsError as Error;
    use std::fs;

    let Some(root) = workspace_root else {
        return Ok(snapshot.project_config_path().to_path_buf());
    };
    let root = root.canonicalize().map_err(|error| {
        Error::invalid_input_with_diagnostic("The workspace directory is unavailable.", error)
    })?;
    if !root.is_dir() {
        return Err(Error::invalid_input(
            "The workspace root is not a directory.",
        ));
    }
    let path = crate::project_config_path(&root);
    let directory = path
        .parent()
        .expect("project configuration has a directory");
    for (target, is_directory) in [(directory, true), (path.as_path(), false)] {
        match fs::symlink_metadata(target) {
            Ok(metadata)
                if (is_directory && metadata.is_dir()) || (!is_directory && metadata.is_file()) => {
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(Error::invalid_input_with_diagnostic(
                    "The workspace configuration path is unavailable.",
                    error,
                ));
            }
            Ok(_) => {
                return Err(Error::invalid_input(
                    "The workspace configuration must be in a regular file inside the workspace.",
                ));
            }
        }
    }
    let global = snapshot.config_path();
    if path == global || global.canonicalize().is_ok_and(|global| global == path) {
        return Err(Error::invalid_input(
            "The selected workspace configuration belongs to the global layer.",
        ));
    }
    Ok(path)
}

/// Build the schema validator used by settings edits.
///
/// A layer document is validated against the *composed* global + workspace
/// configuration rather than on its own, so a workspace override may reference
/// entities that only the global layer declares (for example the provider used
/// by `providers.default_selection`). Validating the workspace document in
/// isolation would reject every such override even though the merged runtime
/// configuration is perfectly valid.
fn runtime_settings_schema_validator(
    snapshot: &Arc<RuntimeSnapshot>,
    workspace_path: &std::path::Path,
) -> impl Fn(&std::path::Path, &str) -> Result<(), agena_runtime::RuntimeConfigSettingsError> + 'static
{
    let global_path = snapshot.config_path().to_path_buf();
    let workspace_path = workspace_path.to_path_buf();
    move |config_path: &std::path::Path, text: &str| {
        let edited_layer = if config_path == global_path {
            agena_runtime_config::ConfigSettingsLayer::Global
        } else {
            agena_runtime_config::ConfigSettingsLayer::Workspace
        };
        crate::config::validate_layered_config_text(
            global_path.as_path(),
            workspace_path.as_path(),
            edited_layer,
            text,
            &crate::config::ProcessEnvironment,
        )
        .map_err(agena_runtime::config_error_to_settings_error)
    }
}

#[async_trait::async_trait]
impl agena_runtime::RuntimeControlService for AgenaRuntime {
    async fn application_ready(&self) -> Result<(), agena_runtime::RuntimeControlServiceError> {
        let mut activated = self.application_activation.lock().await;
        if *activated {
            return Ok(());
        }
        if self.session_api_backend.backend().is_none() {
            return Err(agena_runtime::RuntimeControlServiceError::new(
                "application backend must be installed before activation",
            ));
        }
        if let Some(assistant) = self.assistant_service.get() {
            assistant.start(self.task_control_handle());
        }
        self.publish_application_ready()
            .await
            .map_err(|error| agena_runtime::RuntimeControlServiceError::from_error(&error))?;
        if self.automatic_maintenance {
            self.spawn_background_tasks();
        }
        self.spawn_agent_activity_bridge();
        self.start_scheduler_activity_bridge();
        self.spawn_background_delivery_recovery();
        *activated = true;
        Ok(())
    }

    async fn browser_control(
        &self,
        session_id: i64,
        command: agena_plugin_sdk::browser::BrowserControlCommand,
    ) -> agena_plugin_sdk::error::Result<agena_plugin_sdk::browser::BrowserControlResult> {
        use agena_plugin_sdk::browser::{BrowserControlCommand, BrowserControlResult};
        use agena_plugin_sdk::{PluginError, PluginErrorKind};

        let Some(controller) = self.activities.browser_controller(session_id) else {
            return match command {
                BrowserControlCommand::List => Ok(BrowserControlResult::State {
                    tabs: Vec::new(),
                    human_control: false,
                    help: None,
                }),
                _ => Err(PluginError::from_kind(
                    PluginErrorKind::Disconnected,
                    "The browser is no longer running",
                )),
            };
        };
        let network = if matches!(command, BrowserControlCommand::TakeControl { .. }) {
            let manager = self.session_manager().ok_or_else(|| {
                PluginError::from_kind(
                    PluginErrorKind::HostUnavailable,
                    "Session runtime unavailable",
                )
            })?;
            Some(Arc::new(BrowserOperatorNetwork {
                manager: Arc::downgrade(&manager),
                session_id,
            })
                as Arc<
                    dyn agena_plugin_sdk::browser::BrowserNetworkAuthority,
                >)
        } else {
            None
        };
        controller
            .browser_control(session_id, command, network)
            .await
    }

    fn session_processes(&self, session_id: i64) -> Vec<agena_domain::ProcessSummary> {
        self.activities
            .monitor
            .as_ref()
            .map_or_else(Vec::new, |service| service.list_session(session_id))
    }

    fn session_process(&self, session_id: i64, id: &str) -> Option<agena_domain::ProcessSummary> {
        self.activities
            .monitor
            .as_ref()?
            .summary(id)
            .filter(|process| process.owner_session_id == Some(session_id))
    }

    async fn stop_session_process(
        &self,
        session_id: i64,
        id: &str,
    ) -> Result<Option<agena_domain::ProcessSummary>, agena_runtime::RuntimeControlServiceError>
    {
        let Some(process) = self.session_process(session_id, id) else {
            return Ok(None);
        };
        if process.status != agena_domain::ProcessStatus::Running {
            return Ok(Some(process));
        }
        let Some(service) = self.activities.monitor.clone() else {
            return Ok(None);
        };
        let id = id.to_owned();
        let outcome = tokio::task::spawn_blocking(move || service.stop(&id))
            .await
            .map_err(|error| agena_runtime::RuntimeControlServiceError::from_error(&error))?
            .map_err(|error| agena_runtime::RuntimeControlServiceError::from_error(&error))?;
        Ok(Some(outcome.summary))
    }

    async fn reload(
        &self,
    ) -> Result<agena_runtime::RuntimeReloadReport, agena_runtime::RuntimeControlServiceError> {
        if let Some(completion) = agena_plugin_host::current_plugin_call_completion() {
            let task = self
                .start_plugin_reload_task(completion)
                .map_err(|error| agena_runtime::RuntimeControlServiceError::from_error(&error))?;
            crate::reload::record_deferred_reload(&task.task.id);
            let current = self.current_snapshot();
            return Ok(agena_runtime::RuntimeReloadReport {
                cause: RuntimeReloadCause::Manual,
                previous_generation: current.generation(),
                generation: current.generation(),
                loaded_at: current.loaded_at(),
                deferred_task_id: Some(task.task.id),
            });
        }
        AgenaRuntime::reload(self)
            .await
            .map_err(|error| match error {
                AppError::Cancelled => agena_runtime::RuntimeControlServiceError::Shutdown,
                error => agena_runtime::RuntimeControlServiceError::from_error(&error),
            })
    }

    async fn fetch_provider_client_versions(
        &self,
    ) -> Result<agena_provider::ProviderClientVersions, agena_runtime::RuntimeControlServiceError>
    {
        agena_runtime::fetch_latest_provider_client_versions()
            .await
            .map_err(|error| agena_runtime::RuntimeControlServiceError::from_error(&error))
    }

    fn runtime_metrics(&self) -> agena_runtime::RuntimeMetricsSnapshot {
        agena_runtime::runtime_metrics_snapshot()
    }

    fn mcp_connection_manager(
        &self,
    ) -> Option<std::sync::Arc<agena_mcp_client::McpConnectionManager>> {
        self.current_snapshot().mcp_manager()
    }

    fn start_runtime_reload_task(
        &self,
        cause: agena_runtime::RuntimeReloadCause,
        origin: agena_runtime::RuntimeBackgroundTaskOrigin,
    ) -> Result<
        agena_runtime::RuntimeBackgroundTaskStart,
        agena_runtime::RuntimeBackgroundTaskControlError,
    > {
        AgenaRuntime::start_runtime_reload_task(self, cause, origin)
    }

    fn start_background_task(
        &self,
        kind: agena_runtime::RuntimeBackgroundTaskKind,
        origin: agena_runtime::RuntimeBackgroundTaskOrigin,
        title: String,
        dedupe_key: Option<String>,
        cancellable: bool,
        work: agena_runtime::RuntimeBackgroundTaskWork,
    ) -> Result<
        agena_runtime::RuntimeBackgroundTaskStart,
        agena_runtime::RuntimeBackgroundTaskControlError,
    > {
        AgenaRuntime::spawn_background_task(
            self,
            kind,
            origin,
            title,
            dedupe_key,
            cancellable,
            move |cancel| async move {
                work(cancel).await.map_err(|error| match error {
                    agena_runtime::RuntimeControlServiceError::Shutdown => AppError::Cancelled,
                    error => AppError::config_error(&error),
                })
            },
        )
    }

    fn background_tasks(&self) -> Vec<agena_runtime::RuntimeBackgroundTask> {
        AgenaRuntime::background_tasks(self)
    }

    fn cancel_background_task(
        &self,
        task_id: &str,
    ) -> Result<
        agena_runtime::RuntimeBackgroundTask,
        agena_runtime::RuntimeBackgroundTaskControlError,
    > {
        AgenaRuntime::cancel_background_task(self, task_id)
    }
}

#[async_trait::async_trait]
impl agena_runtime::RuntimeStatusService for AgenaRuntime {
    async fn runtime_status(&self) -> agena_runtime::RuntimeStatusSnapshot {
        let snapshot = self.current_snapshot();
        let mut provider_ids = snapshot.provider_registry().provider_ids();
        provider_ids.sort();

        let mcp = if let Some(manager) = snapshot.mcp_manager() {
            agena_runtime::RuntimeMcpStatus {
                servers: manager
                    .statuses()
                    .await
                    .into_iter()
                    .map(|status| agena_runtime::RuntimeMcpServerStatus {
                        name: status.name,
                        connected: status.connected,
                        tool_count: status.tool_count,
                        network_target: status.network_target,
                        last_failure: status.last_failure.map(Into::into),
                        instructions_present: status.instructions.is_some(),
                        tool_generation: status.tool_generation,
                        resource_generation: status.resource_generation,
                        prompt_generation: status.prompt_generation,
                        last_refresh_failure: status.last_refresh_failure.map(Into::into),
                        reconnect_supervisor_running: status.reconnect_supervisor_running,
                        auth_mode: status.auth_mode.as_str().to_owned(),
                        oauth_health: status.oauth_health.map(|health| {
                            agena_runtime::RuntimeMcpOAuthHealth {
                                credential_state: health.credential_state.as_str().to_owned(),
                                expiry_state: health
                                    .expiry_state
                                    .map(|state| state.as_str().to_owned()),
                                refresh_available: health.refresh_available,
                            }
                        }),
                        credential_conflict: status.credential_conflict.map(|conflict| {
                            agena_runtime::RuntimeMcpCredentialConflict {
                                state: conflict.as_str().to_owned(),
                                recommendation: conflict.recommendation().to_owned(),
                            }
                        }),
                    })
                    .collect(),
            }
        } else {
            agena_runtime::RuntimeMcpStatus::default()
        };

        let lsp = if let Some(registry) = snapshot.lsp_registry() {
            let mut servers = registry.server_specs().await;
            servers.sort_by(|left, right| left.name.cmp(&right.name));
            let diagnostics = registry.collect_diagnostics().await;
            agena_runtime::RuntimeLspStatus {
                diagnostics_count: diagnostics.iter().map(|(_, entries)| entries.len()).sum(),
                files_with_diagnostics: diagnostics.len(),
                servers: servers
                    .into_iter()
                    .map(|server| agena_runtime::RuntimeLspServerStatus {
                        name: server.name,
                        command: server.command,
                        file_extensions: server.file_extensions,
                        root_markers: server.root_markers,
                    })
                    .collect(),
            }
        } else {
            agena_runtime::RuntimeLspStatus::default()
        };

        // One command surface: what the catalog publishes is what every client
        // renders, so the status projection reads that catalog rather than
        // re-deriving a second list from tool tags.
        let commands = {
            let mut commands = snapshot
                .plugin_manager()
                .command_catalog()
                .into_iter()
                .map(|entry| agena_runtime::RuntimeCommandStatus {
                    name: entry.command.id,
                    slash: entry.command.slash,
                    description: entry.command.docs.summary.unwrap_or_default(),
                    aliases: entry.command.aliases,
                    group: entry.command.group,
                    category: entry.command.category,
                    plugin_id: entry.plugin_id.to_string(),
                    target: match entry.command.target {
                        CommandTarget::Client { .. } => "client",
                        CommandTarget::Method { .. } => "method",
                        CommandTarget::Tool { .. } => "tool",
                    }
                    .to_string(),
                })
                .collect::<Vec<_>>();
            commands.sort_by(|left, right| left.name.cmp(&right.name));
            agena_runtime::RuntimeCommandsStatus { commands }
        };

        let session_manager = snapshot.session_manager();
        let session_runtime_available = session_manager.is_some();
        let (automation_available, scheduled_jobs) = match session_manager {
            Some(manager) => (
                agena_runtime::SessionExecutionControl::scheduler_available(manager.as_ref()),
                agena_runtime::SessionExecutionControl::list_scheduled_jobs(manager.as_ref()).await,
            ),
            None => (false, Ok(Vec::new())),
        };
        let plugin_manager = snapshot.plugin_manager();
        agena_runtime::RuntimeStatusSnapshot {
            generation: snapshot.generation(),
            loaded_at: snapshot.loaded_at(),
            workspace_root: self.workspace_root().to_path_buf(),
            config_path: snapshot.config_path().to_path_buf(),
            config_found: snapshot.config_found(),
            provider_ids,
            plugin_count: plugin_manager.plugins().len(),
            session_runtime_available,
            watch_paths: snapshot.watch_paths().to_vec(),
            reload_enabled: snapshot.reload_enabled(),
            reload_interval_secs: snapshot.reload_poll_interval().as_secs(),
            session_gc_enabled: snapshot.session_gc_enabled(),
            session_gc_interval_secs: snapshot.session_gc_interval().as_secs(),
            model_catalog: snapshot.model_catalog_response(),
            model_catalog_refreshing: self.model_catalog_refresh_active(),
            background_tasks: self.background_tasks(),
            automation_available,
            scheduled_jobs,
            mcp,
            lsp,
            commands,
            agent_id: agena_runtime_contracts::identity::AGENA_AGENT_ID.to_string(),
            plugin_surface_catalog: plugin_manager.surface_catalog(),
            tool_registry_generation: plugin_manager.tool_registry_generation(),
            tool_registry_last_event: plugin_manager
                .tool_registry_events_since(None, 1)
                .into_iter()
                .next(),
        }
    }
}

#[async_trait::async_trait]
impl agena_provider::ProviderModelSource for AgenaRuntime {
    fn provider_ids(&self) -> Vec<agena_domain::ProviderId> {
        self.current_snapshot()
            .catalog_source_provider_registry()
            .provider_ids()
            .into_iter()
            .map(agena_domain::ProviderId::new)
            .collect()
    }

    async fn list_models(
        &self,
        provider_id: &agena_domain::ProviderId,
    ) -> Result<Vec<agena_domain::Model>, agena_provider::ProviderCatalogError> {
        self.current_snapshot()
            .catalog_source_provider_registry()
            .list_models(provider_id.as_ref())
            .await
            .map_err(|error| agena_provider::ProviderCatalogError::operation_error(&error))
    }
}

impl AgenaRuntime {
    async fn list_adapter_models_target(
        &self,
        target: crate::config::ProviderAdapterModelsTarget,
        snapshot: Arc<RuntimeSnapshot>,
    ) -> Result<agena_provider::ProviderAdapterModelsListing, agena_provider::ProviderCatalogError>
    {
        let network = snapshot
            .provider_configs()
            .get(target.provider_id.as_str())
            .map(|provider| provider.network)
            .unwrap_or_default();
        let client = crate::provider::ProviderRegistry::build_http_client(
            agena_provider::ProviderHttpClientConfig {
                timeout: std::time::Duration::from_secs(network.request_timeout_secs),
                connect_timeout: std::time::Duration::from_secs(network.connect_timeout_secs),
            },
        )
        .map_err(|error| agena_provider::ProviderCatalogError::operation_error(&error))?;
        let catalog = snapshot.model_catalog().snapshot();
        let adapters = agena_runtime_provider_adapters::config_support::registry::list_provider_adapter_models(
            target.provider_id.as_str(),
            &target.auth,
            &target.adapters,
            Some(&catalog),
            client,
            &crate::config::ProcessEnvironment,
            snapshot.client_identity(),
        )
        .await;
        Ok(agena_provider::ProviderAdapterModelsListing {
            provider_id: target.provider_id,
            adapters: adapters
                .into_iter()
                .map(|adapter| agena_provider::ProviderAdapterModelsEntry {
                    adapter_id: adapter.adapter_id,
                    enabled: adapter.enabled,
                    resolved_base_url: adapter.resolved_base_url,
                    models: adapter.models,
                    failure: adapter.failure,
                })
                .collect(),
        })
    }
}

fn runtime_bootstrap_error(error: AppError) -> agena_runtime::RuntimeBootstrapError {
    match &error {
        AppError::Config(_) | AppError::ConfigErr(_) => {
            agena_runtime::RuntimeBootstrapError::configuration_error(&error)
        }
        AppError::Database(_) | AppError::StorageConfig(_) => {
            agena_runtime::RuntimeBootstrapError::database_error(&error)
        }
        AppError::Io(_) => agena_runtime::RuntimeBootstrapError::io_error(&error),
        _ => agena_runtime::RuntimeBootstrapError::internal_error(&error),
    }
}

fn runtime_database_error(error: agena_runtime::RuntimeDatabaseCompositionError) -> AppError {
    match error {
        agena_runtime::RuntimeDatabaseCompositionError::StorageConfig(error) => {
            AppError::StorageConfig(error)
        }
        agena_runtime::RuntimeDatabaseCompositionError::Database(error) => {
            AppError::Database(error)
        }
    }
}

#[derive(Clone)]
pub(crate) struct AgenaRuntime {
    // All clones refer to one shared owner, including clones wrapped in a new
    // Arc by capability adapters. Weak callbacks must target this owner.
    shared: Arc<AgenaRuntimeShared>,
}

// Exhaustive compile-time proof that `AgenaRuntimeShared` is `Send + Sync`.
const _: fn(&AgenaRuntimeShared) = |shared| {
    fn assert_send_sync<T: Send + Sync>(_: &T) {}
    let AgenaRuntimeShared {
        inner,
        activities,
        live_signals,
        agent_bridge,
        background_completion,
        automatic_maintenance,
        assistant_service,
        session_api_backend,
        application_activation,
        shutdown_completion,
    } = shared;
    assert_send_sync(inner);
    assert_send_sync(activities);
    assert_send_sync(live_signals);
    assert_send_sync(agent_bridge);
    assert_send_sync(background_completion);
    assert_send_sync(automatic_maintenance);
    assert_send_sync(assistant_service);
    assert_send_sync(session_api_backend);
    assert_send_sync(application_activation);
    assert_send_sync(shutdown_completion);
};

// SAFETY: Every field of `AgenaRuntimeShared` is exhaustively proven `Send + Sync`
// above. Explicit impls break the mutually-recursive auto-trait cycle across
// `AgenaRuntime`, `WeakAgenaRuntime`, `RuntimeSnapshot`, `RuntimeHostClient`,
// and `AssistantRuntime` so `rustc` proves `Send + Sync` in O(1).
unsafe impl Send for AgenaRuntime {}
unsafe impl Sync for AgenaRuntime {}
unsafe impl Send for WeakAgenaRuntime {}
unsafe impl Sync for WeakAgenaRuntime {}
unsafe impl Send for AgenaRuntimeShared {}
unsafe impl Sync for AgenaRuntimeShared {}

impl std::ops::Deref for AgenaRuntime {
    type Target = AgenaRuntimeShared;

    fn deref(&self) -> &Self::Target {
        &self.shared
    }
}

#[derive(Clone)]
pub(super) struct WeakAgenaRuntime(std::sync::Weak<AgenaRuntimeShared>);

impl WeakAgenaRuntime {
    pub(super) fn upgrade(&self) -> Option<AgenaRuntime> {
        self.0.upgrade().map(|shared| AgenaRuntime { shared })
    }
}

impl AgenaRuntime {
    pub(super) fn downgrade(&self) -> WeakAgenaRuntime {
        WeakAgenaRuntime(Arc::downgrade(&self.shared))
    }
}

pub(crate) struct AgenaRuntimeShared {
    pub(crate) inner: Arc<AgenaRuntimeInner>,
    pub(crate) activities: Arc<crate::activity::ActivityRuntimeState>,
    pub(crate) live_signals: Arc<crate::live_signal::LiveSignalHub>,
    /// Bounded kernel-feed task retained for the runtime lifetime.
    agent_bridge: Arc<std::sync::Mutex<Option<tokio::task::JoinHandle<()>>>>,
    /// Reliable process event/completion bridge. Agent supervisors publish
    /// their own outcomes directly through the same kernel delivery port.
    background_completion: crate::activity::BackgroundCompletionBridge,
    automatic_maintenance: bool,
    assistant_service: std::sync::OnceLock<Arc<super::assistant::AssistantRuntime>>,
    session_api_backend: agena_session_api::bridge::SessionApiBackendSlot,
    application_activation: tokio::sync::Mutex<bool>,
    shutdown_completion: crate::bootstrap_result::RuntimeShutdownCompletion,
}

pub(crate) type AgenaRuntimeInner = agena_runtime::RuntimeProcessState<
    ConfigLoader<ProcessEnvironment>,
    LoadConfigRequest,
    RuntimeSnapshot,
    AppError,
>;

#[async_trait::async_trait]
impl agena_runtime::RuntimeBootstrapLifecycle for AgenaRuntime {
    fn shutdown(&self) {
        AgenaRuntime::shutdown(self);
    }

    async fn shutdown_and_wait(&self) -> Result<(), crate::RuntimeControlServiceError> {
        AgenaRuntime::shutdown_and_wait(self).await
    }
}

impl AgenaRuntime {
    pub(crate) fn current_snapshot(&self) -> Arc<RuntimeSnapshot> {
        self.inner.control_state.current_snapshot()
    }

    pub(crate) fn session_manager(&self) -> Option<Arc<SessionManager>> {
        self.current_snapshot().session_manager()
    }

    /// Assemble application-facing runtime capabilities once at the concrete
    /// composition boundary. Application consumers receive the runtime-owned
    /// result rather than converting this concrete handle independently.
    pub(super) fn assistant_service(&self) -> Option<Arc<super::assistant::AssistantRuntime>> {
        self.assistant_service.get().cloned()
    }

    pub fn application_services(&self) -> agena_runtime::RuntimeApplicationServices {
        self.application_services_with_manager_option(self.session_manager())
    }

    fn application_services_with_manager_option(
        &self,
        session_manager: Option<Arc<SessionManager>>,
    ) -> agena_runtime::RuntimeApplicationServices {
        let repositories = self.inner.session_kernel.as_ref().map(|kernel| {
            agena_runtime::RuntimeApplicationRepositories {
                memory: Arc::new(MemoryStore::for_workspace(self.workspace_root())),
                workspace: kernel.workspaces.clone(),
                permission_rules: kernel.permissions.clone(),
            }
        });
        let session_kernel = session_manager
            .as_ref()
            .map(|manager| manager.session_kernel());
        let session_queries = session_manager
            .as_ref()
            .map(|manager| manager.clone() as Arc<dyn agena_runtime::SessionQueryService>);
        let execution_control = session_manager
            .as_ref()
            .map(|manager| manager.clone() as Arc<dyn agena_runtime::SessionExecutionControl>);
        let execution_commands = session_manager.as_ref().map(|manager| {
            manager.clone() as Arc<dyn agena_runtime::SessionExecutionCommandService>
        });
        let tool_execution = session_manager
            .as_ref()
            .map(|manager| manager.clone() as Arc<dyn agena_runtime::SessionToolExecutionService>);
        let plugin_commands = session_manager
            .as_ref()
            .map(|manager| manager.clone() as Arc<dyn agena_runtime::SessionPluginCommandService>);
        let acp_sessions = session_manager
            .as_ref()
            .and_then(|manager| manager.acp_scope())
            .map(|manager| agena_runtime::RuntimeAcpSessionServices {
                kernel: manager.session_kernel(),
                queries: manager.clone(),
                control: manager.clone(),
                commands: manager.clone(),
                tools: manager.clone(),
                plugin_commands: manager.clone(),
                permission_rules: manager.acp_permission_rules(),
            });
        agena_runtime::compose_runtime_application_services(
            agena_runtime::RuntimeApplicationServiceCompositionInputs {
                workspace_root: self.workspace_root().to_path_buf(),
                session_api_backend: self.session_api_backend.clone(),
                instance_id: self
                    .inner
                    .session_kernel
                    .as_ref()
                    .map(|kernel| kernel.instance_id.clone()),
                instance_state: self
                    .inner
                    .session_kernel
                    .as_ref()
                    .map(|kernel| kernel.instance_state.clone()),
                repositories,
                assistant_service: self
                    .assistant_service
                    .get()
                    .map(|service| service.clone() as Arc<dyn agena_assistant::AssistantService>),
                provider_catalog: Arc::new(self.clone()),
                model_catalog: Arc::new(self.clone()),
                plugins: Arc::new(self.clone()),
                configuration: Arc::new(self.clone()),
                config_settings: Arc::new(self.clone()),
                control: Arc::new(self.clone()),
                authentication: Arc::new(self.clone()),
                draft_authentication: Arc::new(self.clone()),
                status: Arc::new(self.clone()),
                tools: Arc::new(self.clone()),
                live_signals: {
                    struct Adapter(Arc<agena_runtime::LiveSignalHub>);
                    impl agena_runtime::RuntimeLiveSignalService for Adapter {
                        fn observe(
                            &self,
                            observer: agena_runtime::RuntimeLiveSignalObserver,
                        ) -> Option<agena_runtime::RuntimeLiveSignalObservation>
                        {
                            Some(self.0.observe(observer))
                        }
                        fn subscribe(
                            &self,
                        ) -> Box<dyn agena_runtime::RuntimeLiveSignalSubscription>
                        {
                            self.0
                                .subscribe()
                                .expect("live signal subscription requires a tokio runtime")
                        }
                    }
                    Some(Arc::new(Adapter(Arc::clone(&self.live_signals)))
                        as Arc<dyn agena_runtime::RuntimeLiveSignalService>)
                },
                session_kernel,
                session_queries,
                execution_control,
                execution_commands,
                tool_execution,
                plugin_commands,
                acp_sessions,
            },
        )
    }

    fn runtime_tool_executor(&self) -> ToolExecutor {
        if let Some(manager) = self.session_manager() {
            return manager.tool_executor();
        }

        let snapshot = self.current_snapshot();
        ToolExecutor::new(
            self.workspace_root().to_path_buf(),
            ExecutionPrincipal::new(
                PermissionPolicy::allow_all(),
                ToolPermissionPolicy::allow_all(),
            ),
            snapshot.plugin_manager(),
            None,
            None,
        )
        .with_execution_settings(snapshot.sandbox_enabled(), snapshot.resource_guard())
    }

    pub fn workspace_root(&self) -> &Path {
        &self.inner.workspace_root
    }

    /// Request one runtime-owned drain. The compatibility entrypoint remains
    /// synchronous; shutdown_and_wait observes the same task and cached result.
    pub fn shutdown(&self) {
        let started = self.shutdown_completion.start(|| {
            // Close admission/publication before choosing the notification host.
            self.inner.control_state.shutdown();
            self.background_completion.set_manager(None);
            let bridge = self
                .agent_bridge
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .take();
            if let Some(task) = &bridge {
                task.abort();
            }
            if let Some(service) = self.activities.monitor.as_ref() {
                service.shutdown();
            }
            let session_manager = self.session_manager();
            let session_end = session_manager.as_ref().map(|manager| {
                let notification = manager
                    .broadcast_active_session_end(agena_plugin_host::SessionEndReason::Other);
                if let Some(scheduler) = manager.tool_executor().scheduler() {
                    scheduler.stop();
                }
                manager.request_shutdown();
                notification
            });
            let runtime = self.clone();
            async move {
                // Workers may still own persistence or candidate snapshots
                // after cancellation. Join them before closing the kernel.
                runtime.inner.control_state.shutdown_and_wait().await;
                if let Some(bridge) = bridge
                    && let Err(error) = bridge.await
                    && !error.is_cancelled()
                {
                    return Err(crate::RuntimeControlServiceError::from_error(&error));
                }
                if let Some(manager) = session_manager {
                    loop {
                        match manager.shutdown().await {
                            Ok(()) => break,
                            Err(AppError::PersistenceBusy) => {
                                tracing::warn!(
                                    "waiting for session supervision to persist its final outcomes"
                                );
                                tokio::time::sleep(Duration::from_millis(100)).await;
                            }
                            Err(error) => {
                                return Err(crate::RuntimeControlServiceError::from_error(&error));
                            }
                        }
                    }
                }
                // The active IDs were captured before cancellation. Let
                // post-run and agent bookkeeping finish before session.end
                // can release per-session plugin resources.
                if let Some(notification) = session_end {
                    notification.await;
                }
                // Retired generations share this coordinator. Normal reload
                // keeps their live callers intact; process shutdown reaches
                // this barrier only after those callers and session.end finish.
                let plugin_result = runtime.current_snapshot().shutdown_plugins().await;
                let kernel_result = if let Some(kernel) = runtime.inner.session_kernel.as_ref() {
                    kernel.ports.clone().shutdown().await
                } else {
                    Ok(())
                };
                // Plugin failures must remain visible while still letting the
                // session kernel release its connections.
                let mut errors = Vec::new();
                if let Err(error) = plugin_result {
                    errors.push(format!("plugin retirement failed: {error}"));
                }
                if let Err(error) = kernel_result {
                    errors.push(format!("session kernel shutdown failed: {error}"));
                }
                if errors.is_empty() {
                    Ok(())
                } else {
                    Err(crate::RuntimeControlServiceError::new(errors.join("; ")))
                }
            }
        });
        if let Err(error) = started {
            // A synchronous caller outside Tokio can still close admission.
            // A later asynchronous caller may start the remaining drain.
            self.inner.control_state.shutdown();
            if let Some(manager) = self.session_manager() {
                manager.request_shutdown();
            }
            tracing::error!(%error, "runtime shutdown could not start");
        }
    }

    pub async fn shutdown_and_wait(&self) -> Result<(), crate::RuntimeControlServiceError> {
        self.shutdown();
        self.shutdown_completion.wait().await
    }

    pub async fn reload(&self) -> Result<RuntimeReloadReport, AppError> {
        self.reload_with_cause(RuntimeReloadCause::Manual).await
    }

    pub(crate) fn reload_with_cause<'a>(
        &'a self,
        cause: RuntimeReloadCause,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<RuntimeReloadReport, AppError>> + Send + 'a>,
    > {
        Box::pin(self.reload_with_cause_impl(cause))
    }

    async fn reload_with_cause_impl(
        &self,
        cause: RuntimeReloadCause,
    ) -> Result<RuntimeReloadReport, AppError> {
        let control = self.inner.control_state.task_control();
        let _guard = tokio::select! {
            biased;
            _ = control.cancelled() => return Err(AppError::Cancelled),
            guard = self.inner.control_state.reload_gate().acquire() => guard,
        };
        let previous = self.current_snapshot();
        let next = Arc::new(tokio::select! {
            biased;
            _ = control.cancelled() => return Err(AppError::Cancelled),
            result = RuntimeSnapshot::build_with_previous(
                previous.generation() + 1,
                &self.inner.loader,
                &self.inner.load_request,
                self.inner.workspace_root.as_path(),
                super::SnapshotDatabases {
                    chat: self.inner.session_kernel.clone(),
                    scheduler: self.inner.scheduler_database.clone(),
                },
                previous.session_manager(),
                Arc::clone(&previous),
                self.activities.monitor.clone(),
            ) => result?,
        });
        let report = self.publish_reload_candidate(previous, next, cause)?;
        if self.session_api_backend.backend().is_some() {
            self.publish_application_ready().await.map_err(|error| {
                AppError::Internal(format!(
                    "Runtime generation {} was published, but application.ready failed: {error}",
                    report.generation
                ))
            })?;
        }
        Ok(report)
    }

    async fn publish_application_ready(&self) -> Result<(), AppError> {
        let snapshot = self.current_snapshot();
        snapshot
            .plugin_manager()
            .application_ready()
            .await
            .map_err(|error| AppError::Internal(error.to_string()))?;
        snapshot
            .global_plugin_manager()
            .application_ready()
            .await
            .map_err(|error| AppError::Internal(error.to_string()))?;
        Ok(())
    }

    /// Commit a completed candidate while the caller owns the reload gate.
    /// The lifecycle guard orders all synchronous publication against shutdown.
    pub(super) fn publish_reload_candidate(
        &self,
        previous: Arc<RuntimeSnapshot>,
        next: Arc<RuntimeSnapshot>,
        cause: RuntimeReloadCause,
    ) -> Result<RuntimeReloadReport, AppError> {
        let previous_generation = previous.generation();
        {
            let _publication = self
                .inner
                .control_state
                .task_control()
                .running_guard()
                .ok_or(AppError::Cancelled)?;
            self.apply_tracing_filter(next.tracing_config());
            // Bind before publication; the client's generation check becomes
            // ready with the snapshot swap. Shutdown cannot overtake this
            // synchronous publication after the final lifecycle check.
            next.host_client.bind_runtime(self);
            next.global_host_client.bind_runtime(self);
            next.publish_session_configuration();
            let _ = self.inner.control_state.swap_snapshot(next.clone());
            self.start_scheduler_activity_bridge();
            let host_handle = next.plugin_manager().host_handle();
            super::host_client::install_plugin_host_event_publisher(host_handle, self);
            agena_runtime::install_plugin_host(next.plugin_manager());
            agena_runtime::install_global_plugin_host(next.global_plugin_manager());
        }
        if let Err(error) =
            self.start_model_catalog_refresh_if_needed(RuntimeBackgroundTaskOrigin::System)
        {
            // Publication is complete. Failure to enqueue this independent
            // maintenance operation belongs to the catalog status, and must
            // not turn an already-published reload into a failed task.
            next.model_catalog().record_refresh_failure(
                agena_failure::diagnostic::format_error_chain_with_context(
                    "failed to start model catalog refresh after runtime reload",
                    &error,
                ),
            );
        }

        Ok(RuntimeReloadReport {
            cause,
            previous_generation,
            generation: next.generation(),
            loaded_at: next.loaded_at(),
            deferred_task_id: None,
        })
    }

    pub(crate) fn task_control_handle(&self) -> Arc<TaskControl> {
        self.inner.control_state.task_control_handle()
    }

    pub(crate) fn is_shutdown(&self) -> bool {
        self.inner.control_state.task_control().is_shutdown()
    }

    pub fn background_tasks(&self) -> Vec<RuntimeBackgroundTask> {
        self.inner.control_state.background_tasks().list()
    }

    pub fn model_catalog_refresh_active(&self) -> bool {
        self.inner
            .control_state
            .background_tasks()
            .is_kind_running(RuntimeBackgroundTaskKind::ModelCatalogRefresh)
    }

    pub fn cancel_background_task(
        &self,
        task_id: &str,
    ) -> Result<RuntimeBackgroundTask, RuntimeBackgroundTaskControlError> {
        self.inner.control_state.background_tasks().cancel(task_id)
    }

    pub fn spawn_background_task<F, Fut>(
        &self,
        kind: RuntimeBackgroundTaskKind,
        origin: RuntimeBackgroundTaskOrigin,
        title: impl Into<String>,
        dedupe_key: Option<String>,
        cancellable: bool,
        work: F,
    ) -> Result<RuntimeBackgroundTaskStart, RuntimeBackgroundTaskControlError>
    where
        F: FnOnce(CancellationToken) -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<RuntimeBackgroundTaskOutcome, AppError>>
            + Send
            + 'static,
    {
        self.spawn_boxed_background_task(
            kind,
            origin,
            title.into(),
            dedupe_key,
            cancellable,
            Box::new(move |cancel| Box::pin(work(cancel))),
        )
    }

    fn spawn_boxed_background_task(
        &self,
        kind: RuntimeBackgroundTaskKind,
        origin: RuntimeBackgroundTaskOrigin,
        title: String,
        dedupe_key: Option<String>,
        cancellable: bool,
        work: BoxedRuntimeTaskFactory,
    ) -> Result<RuntimeBackgroundTaskStart, RuntimeBackgroundTaskControlError> {
        if self.is_shutdown() {
            return Err(RuntimeBackgroundTaskControlError::Shutdown);
        }

        let spec = RuntimeBackgroundTaskSpec::new(kind, origin, title, dedupe_key, cancellable);
        self.inner
            .control_state
            .background_tasks()
            .spawn(spec, move |cancel| async move {
                // Cancellation can arrive after the registry has polled its
                // token in this turn. Preserve an explicit cancellation from
                // the work branch instead of recording it as a failed task.
                match work(cancel).await {
                    Err(AppError::Cancelled) => Ok(RuntimeBackgroundTaskOutcome::cancelled(
                        "Runtime operation cancelled.",
                    )),
                    result => result,
                }
            })
    }

    pub fn start_runtime_reload_task(
        &self,
        cause: RuntimeReloadCause,
        origin: RuntimeBackgroundTaskOrigin,
    ) -> Result<RuntimeBackgroundTaskStart, RuntimeBackgroundTaskControlError> {
        if let Some(after) = agena_plugin_host::current_plugin_call_completion() {
            let runtime = self.clone();
            let start = self.spawn_background_task(
                RuntimeBackgroundTaskKind::RuntimeReload,
                origin,
                "Reload runtime after plugin call",
                Some(format!("plugin_reload:{}", after.id())),
                false,
                move |_| async move {
                    after.wait().await;
                    let report = runtime.reload_with_cause(cause).await?;
                    Ok(RuntimeBackgroundTaskOutcome::succeeded(format!(
                        "Runtime generation {} is active",
                        report.generation
                    )))
                },
            )?;
            crate::reload::record_deferred_reload(&start.task.id);
            return Ok(start);
        }
        let dedupe_key = Some("runtime_reload".to_owned());
        let title = match &cause {
            RuntimeReloadCause::Manual => "Reload runtime".to_owned(),
            RuntimeReloadCause::WatchedPathsChanged { paths } => {
                format!(
                    "Reload runtime after {} watched path change(s)",
                    paths.len()
                )
            }
        };
        let runtime = self.clone();
        self.spawn_background_task(
            RuntimeBackgroundTaskKind::RuntimeReload,
            origin,
            title,
            dedupe_key,
            false,
            move |_| async move {
                let report = runtime.reload_with_cause(cause.clone()).await?;
                let message = match &cause {
                    RuntimeReloadCause::Manual => {
                        format!("Runtime reloaded to generation {}.", report.generation)
                    }
                    RuntimeReloadCause::WatchedPathsChanged { paths } => format!(
                        "Runtime reloaded to generation {} after changes in {} watched path(s).",
                        report.generation,
                        paths.len()
                    ),
                };
                Ok(RuntimeBackgroundTaskOutcome::succeeded(message))
            },
        )
    }

    /// A plugin cannot await its own retirement. Keep the accepted control
    /// task outside its callback context and defer mutation until the entire
    /// originating call has returned (including nested calls/streams).
    pub(crate) fn start_plugin_reload_task(
        &self,
        after: agena_plugin_host::PluginCallCompletion,
    ) -> Result<RuntimeBackgroundTaskStart, RuntimeBackgroundTaskControlError> {
        let runtime = self.clone();
        self.spawn_background_task(
            RuntimeBackgroundTaskKind::RuntimeReload,
            RuntimeBackgroundTaskOrigin::System,
            "Reload runtime after plugin call",
            Some(format!("plugin_reload:{}", after.id())),
            false,
            move |_| async move {
                after.wait().await;
                let report = runtime
                    .reload_with_cause(RuntimeReloadCause::Manual)
                    .await?;
                Ok(RuntimeBackgroundTaskOutcome::succeeded(format!(
                    "Runtime reloaded to generation {}.",
                    report.generation
                )))
            },
        )
    }

    pub fn start_model_catalog_refresh(
        &self,
        origin: RuntimeBackgroundTaskOrigin,
    ) -> Result<RuntimeBackgroundTaskStart, RuntimeBackgroundTaskControlError> {
        self.spawn_model_catalog_refresh(origin)
    }

    fn start_model_catalog_refresh_if_needed(
        &self,
        origin: RuntimeBackgroundTaskOrigin,
    ) -> Result<Option<RuntimeBackgroundTaskStart>, RuntimeBackgroundTaskControlError> {
        if !self.automatic_maintenance || self.is_shutdown() {
            return Ok(None);
        }

        if !self
            .current_snapshot()
            .model_catalog()
            .needs_startup_refresh()
        {
            return Ok(None);
        }

        self.spawn_model_catalog_refresh(origin).map(Some)
    }

    fn spawn_model_catalog_refresh(
        &self,
        origin: RuntimeBackgroundTaskOrigin,
    ) -> Result<RuntimeBackgroundTaskStart, RuntimeBackgroundTaskControlError> {
        let runtime = self.clone();
        self.spawn_background_task(
            RuntimeBackgroundTaskKind::ModelCatalogRefresh,
            origin,
            "Refresh model catalog",
            Some("model_catalog_refresh".to_owned()),
            true,
            move |cancel| async move {
                let result: Result<RuntimeBackgroundTaskOutcome, AppError> = async {
                    let snapshot = runtime.current_snapshot();
                    let model_catalog = snapshot.model_catalog();
                    let provider_priorities =
                        agena_runtime::provider_model_catalog_priorities(snapshot.provider_configs());
                    let refreshed = agena_runtime::run_cancellable_refresh(
                        cancel.clone(),
                        || runtime.is_shutdown(),
                        || async {
                            model_catalog
                                .refresh_from_source(
                                    &runtime,
                                    Some(&provider_priorities),
                                )
                                .await
                                .map_err(|error| AppError::config_error(&error))
                        },
                        || async { runtime.reload().await.map(|_| ()) },
                    )
                    .await?;

                    let Some(refreshed) = refreshed else {
                        return Ok(RuntimeBackgroundTaskOutcome::cancelled(
                            "Cancelled before applying the refreshed catalog to the runtime snapshot.",
                        ));
                    };

                    let message = if refreshed.last_failure.is_some() {
                        "Refreshed the model catalog, but some sources were unavailable.".to_owned()
                    } else {
                        "Refreshed model catalog.".to_owned()
                    };

                    Ok(RuntimeBackgroundTaskOutcome::succeeded(message))
                }
                .await;

                if let Err(error) = &result
                    && !matches!(error, AppError::Cancelled)
                {
                    runtime
                        .current_snapshot()
                        .model_catalog()
                        .record_refresh_failure(error.to_string());
                    tracing::warn!(
                        error = %error,
                        origin = ?origin,
                        "background model catalog refresh failed"
                    );
                }

                result
            },
        )
    }

    fn spawn_background_tasks(&self) {
        let janitor_runtime = self.clone();
        let reload_runtime = self.clone();
        let client_versions_runtime = self.clone();
        let model_catalog_runtime = self.clone();
        agena_runtime::spawn_runtime_maintenance_loops(
            self.inner.control_state.task_control(),
            async move {
                let control = janitor_runtime.task_control_handle();
                let interval_runtime = janitor_runtime.clone();
                let tick_runtime = janitor_runtime;
                agena_runtime::run_session_maintenance(
                    control,
                    move || interval_runtime.current_snapshot().session_gc_interval(),
                    move || {
                        let runtime = tick_runtime.clone();
                        async move {
                            if let Some(manager) = runtime.current_snapshot().session_manager() {
                                if let Err(error) = manager.maintenance_tick().await {
                                    tracing::warn!(
                                        error = %error,
                                        "session maintenance failed"
                                    );
                                }
                                let delivery_manager = Arc::clone(&manager);
                                // Await the bounded round so maintenance never overlaps itself.
                                {
                                    if let Err(error) =
                                        delivery_manager.recover_background_deliveries(64).await
                                    {
                                        tracing::warn!(
                                            target: "agena_background",
                                            %error,
                                            "periodic background delivery recovery failed"
                                        );
                                    }
                                }
                            }
                        }
                    },
                )
                .await;
            },
            async move { reload::run(reload_runtime).await },
            async move {
                let control = client_versions_runtime.task_control_handle();
                let mut next_refresh_at = tokio::time::Instant::now();
                let mut failures = 0_u32;
                loop {
                    let enabled = client_versions_runtime
                        .current_snapshot()
                        .provider_client_versions_auto_update();
                    if !enabled {
                        failures = 0;
                        // Config reloads do not own this long-lived maintenance
                        // task, so poll briefly while disabled. Re-enabling the
                        // setting can then take effect without waiting a day.
                        next_refresh_at = tokio::time::Instant::now();
                    }

                    let remaining =
                        next_refresh_at.saturating_duration_since(tokio::time::Instant::now());
                    let wait = provider_client_version_wait_duration(enabled, remaining);
                    if !wait.is_zero() {
                        tokio::select! {
                            biased;
                            _ = control.cancelled() => break,
                            _ = tokio::time::sleep(wait) => {}
                        }
                        continue;
                    }
                    match client_versions_runtime
                        .refresh_provider_client_versions_if_enabled()
                        .await
                    {
                        Ok(true) => {
                            failures = 0;
                            next_refresh_at = tokio::time::Instant::now()
                                + PROVIDER_CLIENT_VERSION_REFRESH_INTERVAL;
                        }
                        Ok(false) => {
                            // The file settings can disable auto-update before
                            // the active runtime snapshot has reloaded.
                            failures = 0;
                            next_refresh_at = tokio::time::Instant::now()
                                + PROVIDER_CLIENT_VERSION_SETTINGS_POLL_INTERVAL;
                        }
                        Err(error) => {
                            failures = failures.saturating_add(1);
                            next_refresh_at = tokio::time::Instant::now()
                                + provider_client_version_retry_delay(failures);
                            tracing::warn!(
                                error = %error,
                                "automatic provider client-version refresh failed"
                            );
                        }
                    }
                }
            },
            async move {
                let control = model_catalog_runtime.task_control_handle();
                loop {
                    tokio::select! {
                        biased;
                        _ = control.cancelled() => break,
                        _ = tokio::time::sleep(MODEL_CATALOG_REFRESH_CHECK_INTERVAL) => {}
                    }
                    if model_catalog_runtime.is_shutdown() {
                        break;
                    }
                    if let Err(error) = model_catalog_runtime
                        .start_model_catalog_refresh_if_needed(RuntimeBackgroundTaskOrigin::System)
                    {
                        model_catalog_runtime
                            .current_snapshot()
                            .model_catalog()
                            .record_refresh_failure(error.to_string());
                        tracing::warn!(
                            error = %error,
                            "failed to enqueue stale model catalog refresh"
                        );
                    }
                }
            },
        );

        if let Err(error) =
            self.start_model_catalog_refresh_if_needed(RuntimeBackgroundTaskOrigin::System)
        {
            self.current_snapshot()
                .model_catalog()
                .record_refresh_failure(error.to_string());
            tracing::error!(
                diagnostic = %agena_failure::diagnostic::format_error_chain(&error),
                "failed to start the initial background model catalog refresh"
            );
        }
    }

    async fn refresh_provider_client_versions_if_enabled(&self) -> Result<bool, AppError> {
        if self.is_shutdown() {
            return Ok(false);
        }
        let snapshot = self.current_snapshot();
        if !snapshot.provider_client_versions_auto_update() {
            return Ok(false);
        }
        let families = unpinned_provider_client_version_families(
            snapshot.provider_client_version_families(),
            &ProcessEnvironment,
        );
        if families.is_empty() {
            return Ok(true);
        }
        let file_settings =
            <Self as agena_runtime::RuntimeConfigSettingsService>::read_file_settings(
                self,
                agena_runtime::ConfigSettingsGetInput {
                    target: agena_runtime::ConfigSettingsPathInput {
                        path: Some("runtime.providers.client_versions".to_owned()),
                    },
                    source: agena_runtime::ConfigSettingsSource::File,
                },
            )
            .map_err(|error| AppError::Internal(error.to_string()))?;
        if !provider_client_versions_file_opted_in(&file_settings.value) {
            return Ok(false);
        }
        let expected_revision = file_settings.revision;
        let latest = fetch_latest_provider_client_versions_for(families)
            .await
            .map_err(|error| AppError::Internal(error.to_string()))?;
        let current = self.current_snapshot();
        if !current.provider_client_versions_auto_update()
            || current.generation() != snapshot.generation()
        {
            return Ok(false);
        }
        let changes =
            changed_provider_client_versions(&current.client_identity().versions(), latest);
        if changes.is_empty() {
            return Ok(true);
        }

        let response = <Self as agena_runtime::RuntimeConfigSettingsService>::patch_file_settings(
            self,
            agena_runtime::ConfigSettingsPatchInput {
                target: agena_runtime::ConfigSettingsPathInput {
                    path: Some("runtime.providers.client_versions".to_owned()),
                },
                changes: serde_json::Value::Object(changes),
                options: agena_runtime::ConfigSettingsEditOptions {
                    expected_revision,
                    dry_run: false,
                    validate: true,
                    reload: true,
                },
            },
        )
        .map_err(|error| AppError::Internal(error.to_string()))?;
        if response.reload_required {
            self.reload().await?;
        }
        tracing::info!(
            generation = self.current_snapshot().generation(),
            "provider client identities refreshed from npm"
        );
        Ok(true)
    }

    fn apply_tracing_filter(&self, tracing: &agena_runtime::RuntimeTracingConfiguration) {
        match agena_runtime::apply_runtime_tracing_filter(&self.inner.control_state, tracing) {
            Ok(false) => {
                tracing::debug!("tracing filter reload skipped or rejected");
            }
            Ok(true) => {}
            Err(err) => {
                tracing::warn!(
                    error = %err,
                    filter = tracing.filter,
                    database = tracing.database,
                    "invalid tracing filter in runtime config"
                );
            }
        }
    }
}
