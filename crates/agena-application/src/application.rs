use std::sync::atomic::{AtomicBool, Ordering};
use std::{
    collections::{BTreeSet, HashMap},
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

use agena_notification::model::NotificationScope;
use agena_provider::{AuthMethodDescriptor, AuthMethodId, CredentialId, ProviderCatalog};
use agena_runtime::{
    RuntimeAuthFlowContinue, RuntimeAuthFlowResult, RuntimeAuthFlowStart, RuntimeCredentialRecord,
    RuntimeProviderAuthError, RuntimeProviderAuthService,
};

use crate::ApplicationError;
use crate::dto::{
    CatalogModelMatchResource, CatalogModelResource, ConfigJsonSources, ModelCatalogListResponse,
    ModelCatalogRefreshResponse, ModelCatalogResponse, ModelCatalogSourceKind,
    RuntimeDiagnosticsResource, RuntimeMetricsResource, RuntimeSnapshotSummaryResource,
};
use crate::service::ApplicationService;
use agena_api::resource::{
    ProviderAuthCredentialResource, ProviderAuthCredentialsResponse,
    ProviderAuthFlowContinueRequest, ProviderAuthFlowResponse, ProviderAuthFlowStartRequest,
    ProviderAuthMethodsResponse, PublicAuthFlowStep,
};

static APPLICATION_FILE_WORKERS: agena_async::BlockingPool = agena_async::BlockingPool::new(8);

#[cfg(test)]
#[path = "application/settings_reload_tests.rs"]
mod settings_reload_tests;

/// Shared in-process application handle.
///
/// Construction remains in the app/runtime composition layer. Presentation
/// code can obtain only the runtime capabilities it needs through this typed
/// handle instead of importing an HTTP/API-server state container.
#[derive(Clone)]
pub struct Application {
    workspace_root: PathBuf,
    instance_id: String,
    server_identity: agena_api::resource::ServerIdentityResource,
    _session_api_backend: Option<Arc<dyn agena_session_api::bridge::SessionApiBackend>>,
    provider_catalog: Arc<dyn ProviderCatalog>,
    model_catalog_runtime: Arc<dyn agena_runtime::ModelCatalogRuntimeService>,
    plugin_runtime: Arc<dyn agena_runtime::PluginRuntimeService>,
    runtime_configuration: Arc<dyn agena_runtime::RuntimeConfigurationService>,
    runtime_config_settings: Arc<dyn agena_runtime::RuntimeConfigSettingsService>,
    runtime_control: Arc<dyn agena_runtime::RuntimeControlService>,
    provider_auth: Arc<dyn RuntimeProviderAuthService>,
    provider_auth_targets: Arc<Mutex<ProviderAuthTargets>>,
    pub(crate) provider_config_edits: Arc<tokio::sync::Mutex<()>>,
    runtime_status: Arc<dyn agena_runtime::RuntimeStatusService>,
    runtime_tools: Arc<dyn agena_runtime::RuntimeToolExecutionService>,
    assistant_service: Option<Arc<dyn agena_assistant::AssistantService>>,
    live_signals: Option<Arc<dyn agena_runtime::RuntimeLiveSignalService>>,
    service: ApplicationService,
    notifications: Arc<agena_runtime_notifications::store::InMemoryNotificationStore>,
    notification_aggregator: Arc<NotificationAggregator>,
    acp: Option<Arc<Application>>,
    session_queries: Option<Arc<dyn agena_runtime::SessionQueryService>>,
    execution_control: Option<Arc<dyn agena_runtime::SessionExecutionControl>>,
    execution_commands: Option<Arc<dyn agena_runtime::SessionExecutionCommandService>>,
    tool_execution: Option<Arc<dyn agena_runtime::SessionToolExecutionService>>,
    plugin_commands: Option<Arc<dyn agena_runtime::SessionPluginCommandService>>,
    pub(crate) part_documents: Arc<crate::application_tools::PartDocumentCache>,
    pub(crate) operation_io: Arc<crate::operation_io::OperationIo>,
    pub(crate) session_api_backend: agena_session_api::bridge::SessionApiBackendSlot,
    pub(crate) server_control: Arc<crate::server_control::ServerControlSlot>,
    pub(crate) file_changes: Arc<crate::application_file_changes::FileChangesProjectionCache>,
}

// Exhaustive compile-time proof that every field of `Application` is `Send + Sync`
// (coinductively breaking the self-referential `acp: Option<Arc<Application>>` cycle).
const _: fn(&Application) = |app| {
    fn assert_send_sync<T: Send + Sync>(_: &T) {}
    let Application {
        workspace_root,
        instance_id,
        server_identity,
        _session_api_backend,
        provider_catalog,
        model_catalog_runtime,
        plugin_runtime,
        runtime_configuration,
        runtime_config_settings,
        runtime_control,
        provider_auth,
        provider_auth_targets,
        provider_config_edits,
        runtime_status,
        runtime_tools,
        assistant_service,
        live_signals,
        service,
        notifications,
        notification_aggregator,
        acp,
        session_queries,
        execution_control,
        execution_commands,
        tool_execution,
        plugin_commands,
        part_documents,
        operation_io,
        session_api_backend,
        server_control,
        file_changes,
    } = app;
    assert_send_sync(workspace_root);
    assert_send_sync(instance_id);
    assert_send_sync(server_identity);
    assert_send_sync(_session_api_backend);
    assert_send_sync(provider_catalog);
    assert_send_sync(model_catalog_runtime);
    assert_send_sync(plugin_runtime);
    assert_send_sync(runtime_configuration);
    assert_send_sync(runtime_config_settings);
    assert_send_sync(runtime_control);
    assert_send_sync(provider_auth);
    assert_send_sync(provider_auth_targets);
    assert_send_sync(provider_config_edits);
    assert_send_sync(runtime_status);
    assert_send_sync(runtime_tools);
    assert_send_sync(assistant_service);
    assert_send_sync(live_signals);
    assert_send_sync(service);
    assert_send_sync(notifications);
    assert_send_sync(notification_aggregator);
    assert_send_sync(acp);
    assert_send_sync(session_queries);
    assert_send_sync(execution_control);
    assert_send_sync(execution_commands);
    assert_send_sync(tool_execution);
    assert_send_sync(plugin_commands);
    assert_send_sync(part_documents);
    assert_send_sync(operation_io);
    assert_send_sync(session_api_backend);
    assert_send_sync(server_control);
    assert_send_sync(file_changes);
};

// SAFETY: Every field is exhaustively proven `Send + Sync` above.
unsafe impl Send for Application {}
unsafe impl Sync for Application {}

#[derive(Default)]
struct NotificationAggregator {
    started: AtomicBool,
    tasks: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>,
}

impl Drop for NotificationAggregator {
    fn drop(&mut self) {
        let tasks = self
            .tasks
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for task in tasks.drain(..) {
            task.abort();
        }
    }
}

/// Runtime session capabilities exposed to application command handling.
/// Message/event projection remains on its separate, explicitly concrete
/// boundary.
#[derive(Clone)]
pub struct ApplicationSessionServices {
    pub execution_control: Arc<dyn agena_runtime::SessionExecutionControl>,
    pub queries: Arc<dyn agena_runtime::SessionQueryService>,
    pub commands: Arc<dyn agena_runtime::SessionExecutionCommandService>,
    pub tool_execution: Arc<dyn agena_runtime::SessionToolExecutionService>,
    pub plugin_commands: Arc<dyn agena_runtime::SessionPluginCommandService>,
}

// Runtime owns the short-lived flow state. Application only keeps the
// global provider to bind when a non-staged flow spans multiple requests.
type ProviderAuthTargets = HashMap<String, (String, Instant)>;
const AUTH_FLOW_TARGET_TTL: Duration = Duration::from_secs(15 * 60);
const AUTH_FLOW_NOT_FOUND: &str =
    "The provider auth flow was not found, expired, or was cancelled.";
const CREDENTIAL_NOT_FOUND: &str = "The provider credential was not found.";

impl Application {
    /// Execute a synchronous application projection or persisted edit outside
    /// Tokio's workers. The owned application keeps its selected service
    /// handles alive, and the bounded pool also covers cancelled callers.
    pub async fn run_blocking<T: Send + 'static>(
        &self,
        operation: impl FnOnce(&Self) -> T + Send + 'static,
    ) -> Result<T, ApplicationError> {
        let application = self.clone();
        APPLICATION_FILE_WORKERS
            .run(move || operation(&application))
            .await
            .map_err(|error| {
                ApplicationError::internal(format!("application worker failed: {error}"))
            })
    }

    /// Build an application handle from the complete Runtime-owned capability
    /// bundle. Normal consumers must use this path: Runtime has already
    /// selected the concrete storage adapters, while Application receives only
    /// storage contracts.
    pub fn from_composed_runtime_services(
        runtime: agena_runtime::RuntimeApplicationServices,
    ) -> Result<Self, ApplicationError> {
        let repositories = runtime.repositories.clone().ok_or_else(|| {
            ApplicationError::internal("runtime application repositories are unavailable")
        })?;
        let agena_runtime::RuntimeApplicationServices {
            workspace_root,
            session_api_backend,
            instance_id,
            instance_state: _,
            repositories: _,
            assistant_service,
            provider_catalog,
            model_catalog,
            plugins,
            configuration,
            config_settings,
            control,
            provider_auth,
            status,
            tools,
            live_signals,
            session_kernel,
            session_queries,
            execution_control,
            execution_commands,
            tool_execution,
            plugin_commands,
            acp_sessions,
        } = runtime;
        let instance_id = instance_id.ok_or_else(|| {
            ApplicationError::internal("runtime instance identity is unavailable")
        })?;
        let mut application = Self {
            server_identity: agena_api::resource::ServerIdentityResource {
                instance_id: instance_id.clone(),
                id: uuid::Uuid::new_v4(),
                pid: std::process::id(),
                started_at: chrono::Utc::now(),
                protocol_version: agena_api::PROTOCOL_VERSION,
            },
            instance_id,
            _session_api_backend: None,
            provider_catalog,
            model_catalog_runtime: model_catalog,
            plugin_runtime: plugins,
            runtime_configuration: configuration,
            runtime_config_settings: config_settings,
            runtime_control: control,
            provider_auth,
            provider_auth_targets: Arc::new(Mutex::default()),
            provider_config_edits: Arc::new(tokio::sync::Mutex::default()),
            runtime_status: status,
            runtime_tools: tools,
            assistant_service,
            live_signals,
            workspace_root: workspace_root.clone(),
            service: ApplicationService::new(
                workspace_root.display().to_string(),
                repositories.memory,
                repositories.workspace,
                repositories.permission_rules,
                session_kernel.ok_or_else(|| {
                    ApplicationError::internal("runtime session kernel is unavailable")
                })?,
            )
            .with_session_commands(execution_commands.clone()),
            notifications: Arc::new(
                agena_runtime_notifications::store::InMemoryNotificationStore::new(512),
            ),
            notification_aggregator: Arc::new(NotificationAggregator::default()),
            acp: None,
            session_queries,
            execution_control,
            execution_commands,
            tool_execution,
            plugin_commands,
            part_documents: Arc::new(Default::default()),
            operation_io: Arc::new(Default::default()),
            session_api_backend: session_api_backend.clone(),
            server_control: Arc::new(Default::default()),
            file_changes: Arc::new(Default::default()),
        };
        let backend = application.create_session_api_backend();
        session_api_backend.install(&backend);
        application._session_api_backend = Some(backend);
        if let Some(agena_runtime::RuntimeAcpSessionServices {
            kernel,
            queries,
            control,
            commands,
            tools,
            plugin_commands,
            permission_rules,
        }) = acp_sessions
        {
            let mut acp = application.clone();
            acp.service = acp
                .service
                .in_acp_scope(kernel, commands.clone(), permission_rules);
            acp.session_queries = Some(queries);
            acp.execution_control = Some(control);
            acp.execution_commands = Some(commands);
            acp.tool_execution = Some(tools);
            acp.plugin_commands = Some(plugin_commands);
            acp.part_documents = Arc::new(Default::default());
            acp.file_changes = Arc::new(Default::default());
            acp.session_api_backend = Default::default();
            let backend = acp.create_session_api_backend();
            acp.session_api_backend.install(&backend);
            acp._session_api_backend = Some(backend);
            application.acp = Some(Arc::new(acp));
        }
        application.spawn_notification_aggregator();
        Ok(application)
    }

    /// Returns the ACP-scoped application view when ACP support is enabled.
    pub fn acp_application(&self) -> Result<&Self, ApplicationError> {
        if self.service.is_acp_scope() {
            return Ok(self);
        }
        self.acp
            .as_deref()
            .ok_or_else(|| ApplicationError::internal("ACP sessions are unavailable"))
    }

    /// Returns the assistant domain service handle when configured.
    pub fn assistant_service(
        &self,
    ) -> Result<&Arc<dyn agena_assistant::AssistantService>, ApplicationError> {
        self.assistant_service.as_ref().ok_or_else(|| {
            ApplicationError::service_unavailable("assistant runtime is unavailable")
        })
    }

    /// Returns the immutable runtime identity record for this server instance.
    pub fn server_identity(&self) -> &agena_api::resource::ServerIdentityResource {
        &self.server_identity
    }

    /// Returns the unique instance identifier for this running application.
    pub fn instance_id(&self) -> &str {
        &self.instance_id
    }

    /// Provider catalog port used by application-facing provider queries.
    pub fn provider_catalog(&self) -> &Arc<dyn ProviderCatalog> {
        &self.provider_catalog
    }

    pub(crate) fn provider_auth(&self) -> &dyn RuntimeProviderAuthService {
        self.provider_auth.as_ref()
    }

    pub(crate) fn provider_auth_method(
        &self,
        method_id: &AuthMethodId,
    ) -> Option<AuthMethodDescriptor> {
        self.provider_auth
            .list_auth_methods()
            .into_iter()
            .find(|descriptor| &descriptor.id == method_id)
    }

    /// Lists authentication methods supported by configured model providers.
    pub fn list_provider_auth_methods(&self) -> ProviderAuthMethodsResponse {
        ProviderAuthMethodsResponse {
            methods: self.provider_auth.list_auth_methods(),
        }
    }

    /// Lists stored provider authentication credentials.
    pub async fn list_provider_auth_credentials(
        &self,
    ) -> Result<ProviderAuthCredentialsResponse, ApplicationError> {
        let credentials = self
            .provider_auth
            .list_credentials()
            .await
            .map_err(|error| {
                provider_auth_credential_error(error, "failed to list provider credentials")
            })?;
        Ok(ProviderAuthCredentialsResponse {
            credentials: credentials
                .into_iter()
                .map(provider_auth_credential_resource)
                .collect(),
        })
    }

    /// Fetches redacted metadata for a single provider authentication credential.
    pub async fn get_provider_auth_credential(
        &self,
        credential_id: &CredentialId,
    ) -> Result<ProviderAuthCredentialResource, ApplicationError> {
        self.provider_auth
            .get_credential(credential_id)
            .await
            .map_err(|error| {
                provider_auth_credential_error(error, "failed to read provider credential")
            })?
            .map(provider_auth_credential_resource)
            .ok_or_else(|| ApplicationError::not_found(CREDENTIAL_NOT_FOUND))
    }

    /// Deletes a stored provider authentication credential.
    pub async fn delete_provider_auth_credential(
        &self,
        credential_id: &CredentialId,
    ) -> Result<bool, ApplicationError> {
        let _edit = self.provider_config_edits.lock().await;
        // Runtime revokes the credential and reloads any bound providers as
        // part of the deletion, including when the caller disconnects.
        self.provider_auth
            .delete_credential(credential_id)
            .await
            .map_err(|error| {
                provider_auth_credential_error(error, "failed to delete provider credential")
            })
    }

    /// Refreshes a renewable provider authentication credential.
    pub async fn refresh_provider_auth_credential(
        &self,
        credential_id: &CredentialId,
    ) -> Result<ProviderAuthCredentialResource, ApplicationError> {
        let _edit = self.provider_config_edits.lock().await;
        let credential = self
            .provider_auth
            .refresh_credential(credential_id)
            .await
            .map_err(|error| {
                provider_auth_credential_error(error, "failed to refresh provider credential")
            })?;
        if !credential.bound_providers.is_empty() {
            self.runtime_control().reload().await.map_err(|error| {
                ApplicationError::runtime_control_error_with_context(
                    "failed to reload runtime after credential refresh",
                    &error,
                )
            })?;
        }
        Ok(provider_auth_credential_resource(credential))
    }

    /// Starts an interactive authentication flow for a model provider.
    pub async fn start_provider_auth_flow(
        &self,
        req: ProviderAuthFlowStartRequest,
    ) -> Result<ProviderAuthFlowResponse, ApplicationError> {
        let target_provider_id = req
            .target_provider_id
            .map(|id| id.trim().to_owned())
            .filter(|id| !id.is_empty());
        let result = self
            .provider_auth
            .start_auth_flow(RuntimeAuthFlowStart {
                method_id: req.method_id,
                flow_id: req.flow_id,
                config: req.config,
                form_values: req.form_values,
                redirect_uri: req.redirect_uri,
                target_provider_id: target_provider_id.clone(),
                staged: req.staged,
            })
            .await
            .map_err(|error| {
                provider_auth_error(
                    error,
                    "failed to start provider auth flow",
                    AUTH_FLOW_NOT_FOUND,
                )
            })?;
        let Some(provider_id) = target_provider_id.filter(|_| !req.staged) else {
            return Ok(provider_auth_flow_response(result));
        };
        match &result.step {
            PublicAuthFlowStep::Completed { .. } => {
                self.complete_provider_auth_binding(result, &provider_id)
                    .await
            }
            PublicAuthFlowStep::Failed { .. } => Ok(provider_auth_flow_response(result)),
            _ => {
                let now = Instant::now();
                let mut targets = self
                    .provider_auth_targets
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                targets.retain(|_, (_, expires_at)| *expires_at > now);
                targets.insert(
                    result.flow_id.clone(),
                    (provider_id, now + AUTH_FLOW_TARGET_TTL),
                );
                Ok(provider_auth_flow_response(result))
            }
        }
    }

    /// Advances an active provider authentication flow with user input or callback data.
    pub async fn continue_provider_auth_flow(
        &self,
        flow_id: &str,
        req: ProviderAuthFlowContinueRequest,
    ) -> Result<ProviderAuthFlowResponse, ApplicationError> {
        let provider_id = self
            .provider_auth_targets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(flow_id)
            .map(|(provider_id, _)| provider_id.clone());
        let result = self
            .provider_auth
            .continue_auth_flow(
                flow_id,
                RuntimeAuthFlowContinue {
                    form_values: req.form_values,
                    callback_url: req.callback_url,
                    code: req.code,
                    state: req.state,
                    poll: req.poll,
                },
            )
            .await
            .map_err(|error| {
                provider_auth_error(
                    error,
                    "failed to continue provider auth flow",
                    AUTH_FLOW_NOT_FOUND,
                )
            })?;

        match &result.step {
            PublicAuthFlowStep::Completed { .. } => {
                self.forget_provider_auth_target(flow_id);
                if let Some(provider_id) = provider_id {
                    return self
                        .complete_provider_auth_binding(result, &provider_id)
                        .await;
                }
            }
            PublicAuthFlowStep::Failed {
                retryable: false, ..
            } => {
                self.forget_provider_auth_target(flow_id);
            }
            _ => {}
        }
        Ok(provider_auth_flow_response(result))
    }

    /// Cancels an active provider authentication flow by `flow_id`.
    pub async fn cancel_provider_auth_flow(&self, flow_id: &str) -> Result<bool, ApplicationError> {
        let cancelled = self.provider_auth.cancel_auth_flow(flow_id).await;
        if cancelled {
            self.forget_provider_auth_target(flow_id);
        }
        Ok(cancelled)
    }

    fn forget_provider_auth_target(&self, flow_id: &str) {
        self.provider_auth_targets
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(flow_id);
    }

    async fn complete_provider_auth_binding(
        &self,
        result: RuntimeAuthFlowResult,
        provider_id: &str,
    ) -> Result<ProviderAuthFlowResponse, ApplicationError> {
        let mut response = provider_auth_flow_response(result);
        if let PublicAuthFlowStep::Completed { credential_id, .. } = &response.step {
            let _edit = self.provider_config_edits.lock().await;
            if crate::provider_studio::save::bind_provider_credential(
                self,
                provider_id,
                &response.method_id,
                credential_id,
            )
            .await?
            {
                response.credential = Some(self.get_provider_auth_credential(credential_id).await?);
            }
        }
        Ok(response)
    }

    /// Lists catalog models along with their origin metadata.
    pub fn list_model_catalog_with_origin(
        &self,
        query: &str,
        origin: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> ModelCatalogListResponse {
        let catalog = self.model_catalog_runtime.model_catalog_response();
        let summary = model_catalog_summary(self.model_catalog_runtime.as_ref(), &catalog);
        let models = model_catalog_resources(&catalog);
        let search = query.trim().to_lowercase();
        let origin = origin
            .map(str::trim)
            .filter(|origin| !origin.is_empty() && *origin != "all");
        let available_origins = models
            .iter()
            .filter_map(|model| {
                let origin = model.origin.as_deref()?.trim();
                (!origin.is_empty()).then(|| origin.to_owned())
            })
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>();
        let filtered = models
            .into_iter()
            .filter(|model| {
                (origin
                    .map(|origin| model.origin.as_deref().map(str::trim) == Some(origin))
                    .unwrap_or(true))
                    && (search.is_empty()
                        || model_catalog_search_text(model).contains(search.as_str()))
            })
            .collect::<Vec<_>>();
        let total = filtered.len();
        let limit = agena_api::pagination::normalize_resource_limit(Some(limit as u64)) as usize;
        let items = filtered.into_iter().skip(offset).take(limit).collect();

        ModelCatalogListResponse {
            summary,
            total,
            offset,
            limit,
            available_origins,
            items,
        }
    }

    /// Resolves raw and canonical catalog IDs into Application resources.
    pub fn lookup_model_catalog_models(&self, model_ids: &[String]) -> Vec<CatalogModelResource> {
        let requested = model_ids
            .iter()
            .flat_map(|model_id| {
                let raw = model_id.trim().to_owned();
                if raw.is_empty() {
                    return Vec::new();
                }
                let canonical = agena_provider::normalized_catalog_model_id(raw.as_str());
                if canonical.is_empty() || canonical == raw {
                    vec![raw]
                } else {
                    vec![raw, canonical]
                }
            })
            .collect::<BTreeSet<_>>();
        let catalog = self.model_catalog_runtime.model_catalog_response();
        model_catalog_resources(&catalog)
            .into_iter()
            .filter(|model| requested.contains(model.model_id.as_str()))
            .collect()
    }

    /// Suggest a catalog entry for each raw provider ID without changing the
    /// provider model or recording a permanent association.
    pub fn match_model_catalog_models(
        &self,
        model_ids: &[String],
    ) -> Vec<CatalogModelMatchResource> {
        let candidates = model_ids
            .iter()
            .map(|model_id| crate::provider_studio::catalog::catalog_lookup_candidates(model_id))
            .collect::<Vec<_>>();
        let lookup_ids = candidates.iter().flatten().cloned().collect::<Vec<_>>();
        let entries = self.lookup_model_catalog_models(&lookup_ids);
        model_ids
            .iter()
            .zip(candidates)
            .map(|(model_id, candidates)| CatalogModelMatchResource {
                model_id: model_id.clone(),
                catalog: crate::provider_studio::catalog::preferred_catalog_model_for_lookup_ids(
                    &entries,
                    &candidates,
                )
                .cloned(),
            })
            .collect()
    }

    /// Starts a user-requested catalog refresh and returns the Application
    /// task/summary resource required by HTTP and terminal presentation.
    pub fn refresh_model_catalog(&self) -> Result<ModelCatalogRefreshResponse, ApplicationError> {
        let task = self
            .model_catalog_runtime
            .start_model_catalog_refresh(agena_runtime::RuntimeBackgroundTaskOrigin::User)
            .map_err(ApplicationError::from)?;
        let catalog = self.model_catalog_runtime.model_catalog_response();
        Ok(ModelCatalogRefreshResponse {
            started: task.started,
            task: crate::dto::runtime_background_task_resource(task.task),
            summary: model_catalog_summary(self.model_catalog_runtime.as_ref(), &catalog),
        })
    }

    /// Stable read-only plugin-host operations for application transports.
    pub fn plugin_runtime(&self) -> &Arc<dyn agena_runtime::PluginRuntimeService> {
        &self.plugin_runtime
    }

    /// Configuration-file editing capabilities adapted by the composed runtime.
    pub fn runtime_config_settings(&self) -> &Arc<dyn agena_runtime::RuntimeConfigSettingsService> {
        &self.runtime_config_settings
    }

    /// Returns the underlying `RuntimeControlService` handle.
    pub fn runtime_control(&self) -> &Arc<dyn agena_runtime::RuntimeControlService> {
        &self.runtime_control
    }

    /// Unified notification store shared by API transports and the TUI.
    pub fn notifications(
        &self,
    ) -> &Arc<agena_runtime_notifications::store::InMemoryNotificationStore> {
        &self.notifications
    }

    /// Wire live surfaces into the unified notification store.
    ///
    /// Projects committed kernel notices and runtime activity changes into
    /// unified notifications without loading transcript history. Outside a Tokio runtime the call is a no-op, so CLI
    /// helpers that compose an `Application` for one-shot queries stay safe.
    pub fn spawn_notification_aggregator(&self) {
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        if self
            .notification_aggregator
            .started
            .swap(true, Ordering::AcqRel)
        {
            return;
        }
        if let Ok(kernel) = self.session_kernel() {
            let reader = kernel.reader.clone();
            if let Ok(mut watch) = reader.watch_all(None) {
                let store = Arc::clone(&self.notifications);
                let task = handle.spawn(async move {
                    loop {
                        let change = match watch.recv().await {
                            Ok(change) => change,
                            Err(agena_storage::kernel::WatchError::Closed) => break,
                            Err(agena_storage::kernel::WatchError::Reset { .. }) => {
                                match reader.watch_all(None) {
                                    Ok(next) => watch = next,
                                    Err(_) => break,
                                }
                                continue;
                            }
                        };
                        for id in &change.affected_entries {
                            let Ok(entry) = reader.entry(change.session, *id).await else {
                                continue;
                            };
                            let agena_storage::kernel::EntryPayload::Notice { text } =
                                &entry.payload
                            else {
                                continue;
                            };
                            use agena_runtime_contracts::part_content::DecodedNotice;
                            let notice = match agena_runtime_contracts::part_content::decode_notice(
                                text,
                            ) {
                                DecodedNotice::Hook(decoded) => {
                                    if let Err(error) = decoded {
                                        tracing::warn!(
                                            session_id = change.session.get(),
                                            entry_id = id.get(),
                                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                                "decode plugin hook notice for notification aggregation",
                                                &error,
                                            ),
                                            "plugin hook notice could not be decoded; skipping notification"
                                        );
                                    }
                                    // Hook activity is transcript content, not a
                                    // user-facing notification.
                                    continue;
                                }
                                DecodedNotice::SystemNotification(decoded) => {
                                    if let Err(error) = decoded {
                                        tracing::warn!(
                                            session_id = change.session.get(),
                                            entry_id = id.get(),
                                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                                "decode background notification for notification aggregation",
                                                &error,
                                            ),
                                            "background notification could not be decoded; skipping notification"
                                        );
                                    }
                                    // Background operations already own their
                                    // activity notification; this notice is the
                                    // typed transcript projection.
                                    continue;
                                }
                                DecodedNotice::Compaction(decoded) => {
                                    if let Err(error) = decoded {
                                        tracing::warn!(
                                            session_id = change.session.get(),
                                            entry_id = id.get(),
                                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                                "decode compaction notice for notification aggregation",
                                                &error,
                                            ),
                                            "compaction notice could not be decoded; skipping notification"
                                        );
                                    }
                                    continue;
                                }
                                DecodedNotice::Failure(decoded) => {
                                    if let Err(error) = decoded {
                                        tracing::warn!(
                                            session_id = change.session.get(),
                                            entry_id = id.get(),
                                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                                "decode execution failure notice for notification aggregation",
                                                &error,
                                            ),
                                            "execution failure notice could not be decoded; skipping notification"
                                        );
                                    }
                                    // Failures are projected as error parts, not
                                    // banner notices.
                                    continue;
                                }
                                DecodedNotice::UserSteer(decoded) => {
                                    if let Err(error) = decoded {
                                        tracing::warn!(
                                            session_id = change.session.get(),
                                            entry_id = id.get(),
                                            diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                                                "decode user steering notice for notification aggregation",
                                                &error,
                                            ),
                                            "user steering notice could not be decoded; skipping notification"
                                        );
                                    }
                                    continue;
                                }
                                DecodedNotice::StructuredNotice(notice) => notice,
                                DecodedNotice::Plain(text) => agena_runtime_contracts::NoticePart {
                                    kind: "session_notice".into(),
                                    summary: text.to_owned(),
                                    detail: None,
                                    title: None,
                                },
                            };
                            let mut notification = agena_runtime_notifications::from_notice_part(
                                &notice,
                                NotificationScope::Session(change.session.get()),
                                entry.created_at_ms,
                            );
                            notification.id =
                                format!("kernel-notice-{}-{}", change.session.get(), id.get());
                            notification.dedup_key = Some(notification.id.clone());
                            if let Err(error) = store.ingest_with(move || notification).await {
                                tracing::error!(%error, "session notice notification failed");
                            }
                        }
                    }
                });
                self.notification_aggregator
                    .tasks
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner)
                    .push(task);
            }
        }
        let store = Arc::clone(&self.notifications);
        let Some(live_signals) = self.live_signals.clone() else {
            return;
        };
        let task = handle.spawn(async move {
            let mut subscription = live_signals.subscribe();
            while let Some(item) = subscription.recv().await {
                tokio::task::consume_budget().await;
                let signal = match item {
                    agena_runtime::RuntimeLiveSignalItem::Signal(signal) => signal,
                    agena_runtime::RuntimeLiveSignalItem::Lagged(_) => continue,
                };
                if let agena_runtime::RuntimeLiveSignal::Activity(activity) = signal
                    && let Err(error) = store
                        .ingest_with(move || {
                            agena_runtime_notifications::from_background_activity(
                                &activity.activity,
                            )
                        })
                        .await
                {
                    tracing::error!(%error, "background activity notification failed");
                }
            }
        });
        self.notification_aggregator
            .tasks
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .push(task);
    }

    pub(crate) fn runtime_status(&self) -> &Arc<dyn agena_runtime::RuntimeStatusService> {
        &self.runtime_status
    }

    pub(crate) fn runtime_configuration(
        &self,
    ) -> &Arc<dyn agena_runtime::RuntimeConfigurationService> {
        &self.runtime_configuration
    }

    pub(crate) fn runtime_tools(&self) -> &Arc<dyn agena_runtime::RuntimeToolExecutionService> {
        &self.runtime_tools
    }

    /// Projects the small runtime-health summary needed by terminal
    /// diagnostics without exposing Runtime status values to App code.
    pub async fn runtime_snapshot_summary(&self) -> RuntimeSnapshotSummaryResource {
        let status = self.runtime_status.runtime_status().await;
        RuntimeSnapshotSummaryResource {
            generation: status.generation,
            loaded_at: status.loaded_at,
            provider_count: status.provider_ids.len(),
            plugin_count: status.plugin_count,
        }
    }

    /// Projects the complete server diagnostic surface without exposing a
    /// RuntimeApplicationServices bundle or Runtime status record to transports.
    pub async fn runtime_diagnostics(&self) -> RuntimeDiagnosticsResource {
        let status = self.runtime_status.runtime_status().await;
        RuntimeDiagnosticsResource {
            generation: status.generation,
            loaded_at: status.loaded_at,
            workspace_root: status.workspace_root,
            config_path: status.config_path,
            config_found: status.config_found,
            provider_ids: status.provider_ids,
            session_runtime_available: status.session_runtime_available,
        }
    }

    /// Projects process-wide Runtime counters for transport presentation.
    pub fn runtime_metrics(&self) -> RuntimeMetricsResource {
        self.runtime_control.runtime_metrics().into()
    }

    /// Returns the complete configuration-source read model used by terminal
    /// settings, provider, permission, and plugin presentation.
    pub fn config_json_sources(&self) -> Result<ConfigJsonSources, ApplicationError> {
        let configuration = self
            .runtime_configuration
            .runtime_configuration()
            .map_err(|error| ApplicationError::internal_error(&error))?;
        let file = self
            .runtime_config_settings
            .read_file_settings(agena_runtime::ConfigSettingsGetInput::default())
            .map_err(|error| ApplicationError::internal_error(&error))?;
        let project_file = self
            .runtime_config_settings
            .read_project_file_settings(agena_runtime::ConfigSettingsGetInput::default(), None)
            .map_err(|error| ApplicationError::internal_error(&error))?;
        let effective = configuration.effective_config;
        Ok(ConfigJsonSources {
            config_path: configuration.config_path,
            config_found: configuration.config_found,
            project_config_path: configuration.project_config_path,
            project_config_found: configuration.project_config_found,
            applied_layers: configuration.applied_layers,
            file: file.value,
            project_file: project_file.value,
            defaults: file.default_value.unwrap_or_default(),
            global_resolved: file.layer_value.unwrap_or_default(),
            workspace_resolved: project_file.layer_value.unwrap_or_default(),
            workspace_inherited: project_file.inherited_value.unwrap_or_default(),
            effective,
        })
    }

    /// Asynchronously reads the active JSON configuration sources across layers.
    pub async fn config_json_sources_async(&self) -> Result<ConfigJsonSources, ApplicationError> {
        self.run_blocking(Self::config_json_sources).await?
    }

    /// Resolves the active configuration path for an editor/process effect.
    pub fn config_path(&self) -> Result<PathBuf, ApplicationError> {
        self.runtime_configuration
            .runtime_configuration()
            .map(|configuration| configuration.config_path)
            .map_err(|error| ApplicationError::internal_error(&error))
    }

    /// Resolves MCP server `instructions` by layering the MCP-specific
    /// `PromptLayer` on top of the global and workspace prompt layers (the same
    /// inheritance model as the `main` profile) and Agena's MCP built-in prompt
    /// foundation.
    pub fn resolve_mcp_instructions(
        &self,
        mcp_layer: &agena_prompt_layers::PromptLayer,
    ) -> Result<agena_prompt_layers::PromptResolution, ApplicationError> {
        let configuration = self
            .runtime_configuration
            .runtime_configuration()
            .map_err(|error| ApplicationError::internal_error(&error))?;
        let prompts: agena_runtime::PromptLayersConfig = configuration
            .effective_config
            .get("prompts")
            .cloned()
            .map(serde_json::from_value)
            .transpose()
            .map_err(|error| ApplicationError::internal_error(&error))?
            .unwrap_or_default();
        let workspace = self.workspace_root.to_string_lossy();
        agena_runtime::resolve_mcp_instructions(&prompts, mcp_layer, workspace.as_ref())
            .map_err(|error| ApplicationError::bad_request_error(&error))
    }

    /// Returns the inner `ApplicationService` facade.
    pub fn service(&self) -> &ApplicationService {
        &self.service
    }

    /// Returns the Git source-control projection shared by CLI, TUI, and
    /// transport consumers.
    pub async fn git_status(&self) -> Result<crate::dto::GitStatusResource, ApplicationError> {
        self.service.git_status().await
    }

    /// Initializes source control through the application use case while
    /// sharing status queries across clients.
    pub async fn git_init(&self) -> Result<crate::dto::GitStatusResource, ApplicationError> {
        self.service.git_init().await
    }

    /// Returns the raw version-control patch used by the application-facing
    /// review flow.
    pub async fn vcs_diff_raw(&self) -> Result<String, ApplicationError> {
        self.service.vcs_diff_raw().await
    }

    /// Stages workspace changes through the application-owned Git use case.
    pub async fn git_stage(
        &self,
        request: crate::dto::GitStageRequest,
    ) -> Result<crate::dto::GitStatusResource, ApplicationError> {
        self.service.git_stage(request).await
    }

    /// Creates a commit through the application-owned Git use case.
    pub async fn git_commit(
        &self,
        request: crate::dto::GitCommitRequest,
    ) -> Result<crate::dto::GitCommitResource, ApplicationError> {
        match request.workspace_id {
            Some(workspace_id) => {
                self.service
                    .git_commit_for_workspace(workspace_id, request)
                    .await
            }
            None => self.service.git_commit(request).await,
        }
    }

    /// Creates a pull request through the application-owned Git use case.
    pub async fn git_create_pull_request(
        &self,
        request: crate::dto::GitPullRequestCreateRequest,
    ) -> Result<crate::dto::GitPullRequestResource, ApplicationError> {
        match request.workspace_id {
            Some(workspace_id) => {
                self.service
                    .git_create_pull_request_for_workspace(workspace_id, request)
                    .await
            }
            None => self.service.git_create_pull_request(request).await,
        }
    }

    /// Returns the root path of the application's primary workspace.
    pub fn workspace_root(&self) -> &std::path::Path {
        self.workspace_root.as_path()
    }

    /// Read-only session projections are exposed independently from the
    /// concrete manager so header-only message queries do not materialize it.
    pub fn session_query_service(
        &self,
    ) -> Result<Arc<dyn agena_runtime::SessionQueryService>, ApplicationError> {
        self.session_queries.clone().ok_or_else(|| {
            ApplicationError::service_unavailable("session query service not initialised")
        })
    }

    /// Returns the session execution service bundle used by session run handlers.
    pub fn session_execution_services(
        &self,
    ) -> Result<ApplicationSessionServices, ApplicationError> {
        Ok(ApplicationSessionServices {
            execution_control: self.execution_control.clone().ok_or_else(|| {
                ApplicationError::service_unavailable("session runtime not initialised")
            })?,
            queries: self.session_query_service()?,
            commands: self.execution_commands.clone().ok_or_else(|| {
                ApplicationError::service_unavailable("session runtime not initialised")
            })?,
            tool_execution: self.tool_execution.clone().ok_or_else(|| {
                ApplicationError::service_unavailable("session runtime not initialised")
            })?,
            plugin_commands: self.plugin_commands.clone().ok_or_else(|| {
                ApplicationError::service_unavailable("session runtime not initialised")
            })?,
        })
    }

    /// Read and business command capabilities; no mutable transcript aggregate.
    pub fn session_kernel(
        &self,
    ) -> Result<&agena_storage::kernel::SessionKernel, ApplicationError> {
        Ok(self.service.session_kernel())
    }

    /// Ephemeral non-part signals (activities/plugins/tool registry). These
    /// are best-effort observer notifications and are never persisted.
    pub fn live_signal_service(
        &self,
    ) -> Result<Arc<dyn agena_runtime::RuntimeLiveSignalService>, ApplicationError> {
        self.live_signals.clone().ok_or_else(|| {
            ApplicationError::service_unavailable("runtime live signals not initialised")
        })
    }

    /// Complete runtime status projection shared by the process-local Studio
    /// health surface and the WS/IPC protocol. REST and WS handlers call this
    /// instead of assembling the record themselves.
    pub async fn runtime_status_response(
        &self,
    ) -> Result<agena_api::resource::RuntimeStatusResponse, ApplicationError> {
        use agena_api::resource::{
            DefaultSelectionResource, ModelCatalogResponse, RuntimeAutomationResource,
            RuntimeCommandResource, RuntimeCommandsResource, RuntimeLspResource,
            RuntimeLspServerResource, RuntimeMcpResource, RuntimeMcpServerResource,
            RuntimeOperatorResource, RuntimePluginSurfaceResource, RuntimeStatusResponse,
            RuntimeTaskResource,
        };

        let status = self.runtime_status().runtime_status().await;
        let catalog = status.model_catalog;
        let selection = self.provider_catalog().default_selection();
        let default_selection = (!selection.is_empty()).then_some(DefaultSelectionResource {
            provider: selection.provider,
            adapter: selection.adapter,
            model: selection.model,
            thinking_mode: selection.thinking_mode,
            speed_mode: selection.speed_mode,
            verbosity: selection.verbosity,
        });
        let model_catalog = ModelCatalogResponse {
            refreshing: status.model_catalog_refreshing,
            last_refresh_at: catalog.last_refresh_at,
            last_successful_source: catalog
                .last_successful_source
                .map(model_catalog_source_kind_from_domain),
            last_failure: catalog.last_failure.map(Into::into),
            model_count: catalog.models.len(),
        };
        let background_tasks = status
            .background_tasks
            .into_iter()
            .map(crate::dto::runtime_background_task_resource)
            .collect();

        let mcp = RuntimeMcpResource {
            server_count: status.mcp.servers.len(),
            tool_count: status
                .mcp
                .servers
                .iter()
                .map(|server| server.tool_count)
                .sum(),
            servers: status
                .mcp
                .servers
                .into_iter()
                .map(|server| RuntimeMcpServerResource {
                    name: server.name,
                    tool_count: server.tool_count,
                })
                .collect(),
        };
        let lsp = RuntimeLspResource {
            server_count: status.lsp.servers.len(),
            diagnostics_count: status.lsp.diagnostics_count,
            files_with_diagnostics: status.lsp.files_with_diagnostics,
            servers: status
                .lsp
                .servers
                .into_iter()
                .map(|server| RuntimeLspServerResource {
                    name: server.name,
                    command: server.command,
                    file_extensions: server.file_extensions,
                    root_markers: server.root_markers,
                })
                .collect(),
        };
        let commands = RuntimeCommandsResource {
            client_count: status
                .commands
                .commands
                .iter()
                .filter(|command| command.target == "client")
                .count(),
            served_count: status
                .commands
                .commands
                .iter()
                .filter(|command| command.target != "client")
                .count(),
            commands: status
                .commands
                .commands
                .into_iter()
                .map(|command| RuntimeCommandResource {
                    name: command.name,
                    slash: command.slash,
                    description: command.description,
                    aliases: command.aliases,
                    group: command.group,
                    category: command.category,
                    plugin_id: command.plugin_id,
                    target: command.target,
                })
                .collect(),
        };
        let mut jobs = status
            .scheduled_jobs
            .map_err(|error| ApplicationError::from_failure(error.failure))?;
        crate::service::sort_jobs_for_display(&mut jobs);
        let automation = RuntimeAutomationResource {
            enabled: status.automation_available,
            job_count: jobs.len(),
            recent_jobs: jobs
                .into_iter()
                .take(10)
                .map(crate::service::scheduled_job_resource)
                .collect(),
        };
        Ok(RuntimeStatusResponse {
            generation: status.generation,
            loaded_at: status.loaded_at,
            workspace_root: status.workspace_root.display().to_string(),
            config_path: status.config_path.display().to_string(),
            config_found: status.config_found,
            provider_ids: status.provider_ids,
            plugin_count: status.plugin_count,
            session_runtime_available: status.session_runtime_available,
            watch_paths: status
                .watch_paths
                .iter()
                .map(|path| path.display().to_string())
                .collect(),
            reload: RuntimeTaskResource {
                enabled: status.reload_enabled,
                interval_secs: status.reload_interval_secs,
            },
            session_gc: RuntimeTaskResource {
                enabled: status.session_gc_enabled,
                interval_secs: status.session_gc_interval_secs,
            },
            model_catalog: Some(model_catalog),
            default_selection,
            background_tasks,
            automation,
            operator: RuntimeOperatorResource {
                mcp,
                lsp,
                agent_id: status.agent_id,
                commands,
                plugins: RuntimePluginSurfaceResource {
                    catalog: plugin_surface_catalog_resource_from_domain(
                        status.plugin_surface_catalog,
                    ),
                    tool_registry_generation: status.tool_registry_generation,
                    tool_registry_last_event: status.tool_registry_last_event,
                },
            },
        })
    }
}

fn model_catalog_summary(
    runtime: &dyn agena_runtime::ModelCatalogRuntimeService,
    catalog: &agena_provider::ModelCatalogResponse,
) -> ModelCatalogResponse {
    ModelCatalogResponse {
        refreshing: runtime.model_catalog_refresh_active(),
        last_refresh_at: catalog.last_refresh_at,
        last_successful_source: catalog
            .last_successful_source
            .map(model_catalog_source_kind_from_domain),
        last_failure: catalog.last_failure.as_ref().map(Into::into),
        model_count: catalog.models.len(),
    }
}

pub(crate) fn provider_auth_credential_error(
    error: RuntimeProviderAuthError,
    context: &'static str,
) -> ApplicationError {
    provider_auth_error(error, context, CREDENTIAL_NOT_FOUND)
}

fn provider_auth_error(
    error: RuntimeProviderAuthError,
    context: &'static str,
    not_found_message: &'static str,
) -> ApplicationError {
    match error {
        RuntimeProviderAuthError::NotFound(message) => {
            ApplicationError::not_found_with_diagnostic(not_found_message, message)
        }
        RuntimeProviderAuthError::InvalidInput(_) => ApplicationError::bad_request_error(&error),
        RuntimeProviderAuthError::Unavailable(message) => {
            ApplicationError::service_unavailable(message)
        }
        RuntimeProviderAuthError::Internal(error) => {
            ApplicationError::internal_error_with_context(context, error.as_ref())
        }
    }
}

fn provider_auth_credential_resource(
    record: RuntimeCredentialRecord,
) -> ProviderAuthCredentialResource {
    let RuntimeCredentialRecord {
        credential_id,
        method_id,
        owner_plugin,
        state,
        summary,
        bound_providers,
        refresh_supported,
        created_at_ms,
        updated_at_ms,
    } = record;
    ProviderAuthCredentialResource {
        credential_id,
        method_id,
        owner_plugin,
        state,
        summary,
        bound_providers,
        refresh_supported,
        created_at_ms,
        updated_at_ms,
    }
}

fn provider_auth_flow_response(result: RuntimeAuthFlowResult) -> ProviderAuthFlowResponse {
    let RuntimeAuthFlowResult {
        flow_id,
        method_id,
        step,
        credential,
    } = result;
    ProviderAuthFlowResponse {
        flow_id,
        method_id,
        step,
        credential: credential.map(provider_auth_credential_resource),
    }
}

fn model_catalog_resources(
    catalog: &agena_provider::ModelCatalogResponse,
) -> Vec<CatalogModelResource> {
    catalog
        .models
        .iter()
        .cloned()
        .map(|model| {
            crate::dto::catalog_model_resource_from_record(model, catalog.last_successful_source)
        })
        .collect()
}

fn model_catalog_search_json<T: serde::Serialize>(value: &T, field: &str) -> String {
    match serde_json::to_string(value) {
        Ok(value) => value,
        Err(error) => {
            tracing::error!(
                model_catalog_field = field,
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    format!("serialize model catalog {field} for search indexing"),
                    &error,
                ),
                "model catalog search text omitted an unserializable field"
            );
            String::new()
        }
    }
}

fn model_catalog_search_text(model: &CatalogModelResource) -> String {
    let thinking_mode_text = model
        .thinking_modes
        .iter()
        .flat_map(|(name, mode)| {
            [
                name.clone(),
                mode.display_name.clone().unwrap_or_default(),
                mode.description.clone().unwrap_or_default(),
                mode.thinking
                    .as_ref()
                    .map(|value| model_catalog_search_json(value, "thinking mode"))
                    .unwrap_or_default(),
            ]
        })
        .collect::<Vec<_>>()
        .join("\n");
    let speed_mode_text = model
        .speed_modes
        .iter()
        .flat_map(|(name, mode)| {
            [
                name.clone(),
                mode.display_name.clone().unwrap_or_default(),
                mode.description.clone().unwrap_or_default(),
                model_catalog_search_json(&mode.request_override, "speed-mode request override"),
                model_catalog_search_json(&mode.adapter_overrides, "speed-mode adapter overrides"),
            ]
        })
        .collect::<Vec<_>>()
        .join("\n");

    [
        model.model_id.clone(),
        model.display_name.clone().unwrap_or_default(),
        model.origin.clone().unwrap_or_default(),
        model.description.clone().unwrap_or_default(),
        model
            .context_window_tokens
            .map(|value| value.to_string())
            .unwrap_or_default(),
        model
            .max_input_tokens
            .map(|value| value.to_string())
            .unwrap_or_default(),
        model
            .max_output_tokens
            .map(|value| value.to_string())
            .unwrap_or_default(),
        match model.source {
            ModelCatalogSourceKind::Generated => "generated".to_owned(),
            ModelCatalogSourceKind::Cache => "cache".to_owned(),
        },
        model.source_label.clone().unwrap_or_default(),
        model
            .lifecycle
            .map(|value| match value {
                agena_domain::ModelLifecycle::Active => "active",
                agena_domain::ModelLifecycle::Preview => "preview",
                agena_domain::ModelLifecycle::Beta => "beta",
                agena_domain::ModelLifecycle::Alpha => "alpha",
                agena_domain::ModelLifecycle::Experimental => "experimental",
                agena_domain::ModelLifecycle::Deprecated => "deprecated",
            })
            .unwrap_or_default()
            .to_owned(),
        thinking_mode_text,
        speed_mode_text,
    ]
    .into_iter()
    .filter(|value| !value.trim().is_empty())
    .collect::<Vec<_>>()
    .join("\n")
    .to_lowercase()
}

/// Converts a domain model-catalog source kind into its API resource representation.
pub fn model_catalog_source_kind_from_domain(
    value: agena_provider::ModelCatalogSnapshotSourceKind,
) -> agena_api::resource::ModelCatalogSourceKind {
    match value {
        agena_provider::ModelCatalogSnapshotSourceKind::Generated => {
            agena_api::resource::ModelCatalogSourceKind::Generated
        }
        agena_provider::ModelCatalogSnapshotSourceKind::Cache => {
            agena_api::resource::ModelCatalogSourceKind::Cache
        }
    }
}

fn plugin_surface_catalog_resource_from_domain(
    value: agena_plugin_host::PluginSurfaceCatalog,
) -> agena_api::resource::PluginSurfaceCatalogResource {
    use agena_api::resource::{
        PluginCommandResource, PluginDisplayContributionResource, PluginSurfaceCatalogResource,
        PluginTerminalSurfaceCatalogResource, PluginThemeColorsResource,
        PluginThemePaletteResource,
    };

    PluginSurfaceCatalogResource {
        commands: value
            .commands
            .into_iter()
            .map(|item| PluginCommandResource {
                plugin_id: item.plugin_id.to_string(),
                accepts_empty_input: item.accepts_empty_input,
                default_input: item.default_input,
                command: item.command,
            })
            .collect(),
        terminal: PluginTerminalSurfaceCatalogResource {
            display: value
                .terminal
                .display
                .into_iter()
                .map(|item| PluginDisplayContributionResource {
                    plugin_id: item.plugin_id.to_string(),
                    id: item.contribution.id,
                    kind: item.contribution.kind,
                    priority: item.contribution.priority,
                    content: item.contribution.content,
                })
                .collect(),
            themes: value
                .terminal
                .themes
                .into_iter()
                .map(|theme| PluginThemePaletteResource {
                    id: theme.id,
                    plugin_id: theme.plugin_id.to_string(),
                    display_name: theme.display_name,
                    colors: PluginThemeColorsResource {
                        muted: theme.colors.muted.map(|color| color.as_str().to_owned()),
                        accent: theme.colors.accent.map(|color| color.as_str().to_owned()),
                        info: theme.colors.info.map(|color| color.as_str().to_owned()),
                        success: theme.colors.success.map(|color| color.as_str().to_owned()),
                        warning: theme.colors.warning.map(|color| color.as_str().to_owned()),
                        danger: theme.colors.danger.map(|color| color.as_str().to_owned()),
                        special: theme.colors.special.map(|color| color.as_str().to_owned()),
                        selection_fg: theme
                            .colors
                            .selection_fg
                            .map(|color| color.as_str().to_owned()),
                        selection_bg: theme
                            .colors
                            .selection_bg
                            .map(|color| color.as_str().to_owned()),
                    },
                })
                .collect(),
        },
    }
}
