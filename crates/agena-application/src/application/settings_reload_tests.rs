use super::Application;
use crate::{
    ApplicationError,
    dispatch::{dispatch_command, dispatch_query},
    provider_studio::ProviderStudioSaveError,
};
use agena_api::{
    commands::CommandResult,
    management::{
        AuthCommand, AuthQuery, ManagementCommand, ManagementQuery, ProviderCommand, ProviderQuery,
        SettingsCommand, provider::*, settings::*,
    },
    queries::{Query, QueryResult},
};
use agena_failure::FailureCategory;
use agena_runtime::{
    RuntimeBackgroundTask, RuntimeBackgroundTaskControlError, RuntimeBackgroundTaskKind,
    RuntimeBackgroundTaskOrigin, RuntimeBackgroundTaskStart, RuntimeBackgroundTaskWork,
    RuntimeControlService, RuntimeControlServiceError, RuntimeMetricsSnapshot, RuntimeReloadCause,
    RuntimeReloadReport,
};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

/// Fail before publication once, then use the real runtime and session reload.
struct FailFirstReload {
    inner: Arc<dyn RuntimeControlService>,
    attempts: AtomicUsize,
}

#[async_trait::async_trait]
impl RuntimeControlService for FailFirstReload {
    async fn reload(&self) -> Result<RuntimeReloadReport, RuntimeControlServiceError> {
        if self.attempts.fetch_add(1, Ordering::SeqCst) == 0 {
            return Err(RuntimeControlServiceError::new(
                "injected runtime preparation failure before publication",
            ));
        }
        self.inner.reload().await
    }

    fn runtime_metrics(&self) -> RuntimeMetricsSnapshot {
        self.inner.runtime_metrics()
    }

    fn start_runtime_reload_task(
        &self,
        cause: RuntimeReloadCause,
        origin: RuntimeBackgroundTaskOrigin,
    ) -> Result<RuntimeBackgroundTaskStart, RuntimeBackgroundTaskControlError> {
        self.inner.start_runtime_reload_task(cause, origin)
    }

    fn start_background_task(
        &self,
        kind: RuntimeBackgroundTaskKind,
        origin: RuntimeBackgroundTaskOrigin,
        title: String,
        dedupe_key: Option<String>,
        cancellable: bool,
        work: RuntimeBackgroundTaskWork,
    ) -> Result<RuntimeBackgroundTaskStart, RuntimeBackgroundTaskControlError> {
        self.inner
            .start_background_task(kind, origin, title, dedupe_key, cancellable, work)
    }

    fn background_tasks(&self) -> Vec<RuntimeBackgroundTask> {
        self.inner.background_tasks()
    }

    fn cancel_background_task(
        &self,
        task_id: &str,
    ) -> Result<RuntimeBackgroundTask, RuntimeBackgroundTaskControlError> {
        self.inner.cancel_background_task(task_id)
    }
}

struct Fixture {
    application: Application,
    runtime: agena_runtime::RuntimeBootstrapResult,
    directory: tempfile::TempDir,
}

impl Fixture {
    async fn with_config(config: Value) -> Self {
        Self::with_catalog(config, None).await
    }

    async fn with_catalog(mut config: Value, catalog: Option<Value>) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        std::fs::create_dir(root.join("workspace")).unwrap();
        let plugins = agena_bundled_plugins::plugins::sources::bundled_plugin_entries()
            .into_keys()
            .map(|id| (id, json!({"enabled":false,"package":{"kind":"static"}})))
            .collect::<serde_json::Map<String, Value>>();
        config["plugins"] = json!({"list":plugins});
        std::fs::write(
            root.join("agena.json"),
            serde_json::to_vec(&config).unwrap(),
        )
        .unwrap();
        let database_path = root.join("test.sqlite");
        if let Some(document) = catalog {
            let sqlite = agena_storage_sqlite::open_kernel_runtime(&format!(
                "sqlite://{}?mode=rwc",
                database_path.display()
            ))
            .await
            .unwrap();
            sqlite
                .model_catalog
                .write_cache(&agena_storage::ModelCatalogCacheRecord {
                    fetched_at_unix_ms: chrono::Utc::now().timestamp_millis(),
                    source: "cache".to_owned(),
                    document,
                })
                .await
                .unwrap();
            sqlite.ports.clone().shutdown().await.unwrap();
        }
        let (application, runtime) =
            Application::bootstrap(agena_runtime::RuntimeBootstrapRequest {
                workspace_root: Some(root.join("workspace")),
                config_path: Some(root.join("agena.json")),
                database_path: Some(database_path),
                automatic_maintenance: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
        Self {
            application,
            runtime,
            directory,
        }
    }

    async fn command(&self, value: Value) -> Value {
        serde_json::to_value(
            crate::dispatch::dispatch_command(
                &self.application,
                serde_json::from_value(value).unwrap(),
            )
            .await
            .unwrap(),
        )
        .unwrap()
    }
    async fn management_command(
        &self,
        command: ManagementCommand,
    ) -> Result<Value, ApplicationError> {
        let CommandResult::Data(value) =
            dispatch_command(&self.application, command.into()).await?
        else {
            panic!("expected a management command result");
        };
        Ok(value)
    }

    async fn management_query(&self, query: ManagementQuery) -> Value {
        let QueryResult::Data(value) = dispatch_query(&self.application, query.into())
            .await
            .unwrap()
        else {
            panic!("expected a management query result");
        };
        value
    }

    fn saved_config(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self.directory.path().join("agena.json")).unwrap())
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.runtime.shutdown();
    }
}

async fn assert_session_path_modes(
    application: &Application,
    session_id: i64,
    workspace: &str,
    external: &str,
) {
    let session = serde_json::to_value(
        application
            .session_execution_resource(session_id)
            .await
            .unwrap(),
    )
    .unwrap();
    let execution = &session["execution"];
    assert!(execution["selected_permission"].get("path").is_none());
    for source in ["inherited_permission", "effective_permission"] {
        assert_eq!(execution[source]["path"]["workspace"], workspace);
        assert_eq!(execution[source]["path"]["external"], external);
    }
}

fn permission_save() -> SettingsCommand {
    SettingsCommand::SetLayer {
        layer: ConfigSettingsLayer::Global,
        workspace_id: None,
        input: ConfigSettingsSetInput {
            path: "permission".into(),
            value: json!({"path":{"workspace":"readwrite","external":"readonly"}}),
            options: ConfigSettingsEditOptions {
                expected_revision: None,
                dry_run: false,
                validate: true,
                reload: true,
            },
        },
    }
}

async fn isolated_runtime(test_name: &str) -> bool {
    const CHILD_GUARD: &str = "AGENA_SETTINGS_RELOAD_TEST_CHILD";
    if std::env::var(CHILD_GUARD).as_deref() == Ok(test_name) {
        let isolated_storage = std::env::var_os("AGENA_DATA_DIR")
            .expect("the isolated runtime requires its private data directory");
        agena_storage_layout::StorageLayout::initialize_process(isolated_storage).unwrap();
        return true;
    }
    // StorageLayout is process-wide. Each child runs the real runtime with
    // its own data directory, including the vault, plugin storage and cache.
    let storage = tempfile::tempdir().unwrap();
    let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
    command
        .arg(format!("application::settings_reload_tests::{test_name}"))
        .args([
            "--exact",
            "--nocapture",
            "--test-threads=1",
            "--format=pretty",
        ])
        .env(CHILD_GUARD, test_name)
        .env("AGENA_DATA_DIR", storage.path())
        .env("AGENA_DISABLE_PUBLIC_MODEL_CATALOG_SOURCES", "1")
        .env("AWS_CONFIG_FILE", storage.path().join("aws-config"))
        .env(
            "AWS_SHARED_CREDENTIALS_FILE",
            storage.path().join("aws-credentials"),
        )
        .kill_on_drop(true);
    let output = tokio::time::timeout(std::time::Duration::from_secs(90), command.output())
        .await
        .expect("isolated settings test timed out")
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        output.status.success(),
        "isolated test failed:\n{stdout}\n{stderr}"
    );
    assert!(
        stdout.contains("1 passed"),
        "the isolated test did not run:\n{stdout}"
    );
    false
}

#[tokio::test]
async fn identical_permission_save_retries_failed_reload_and_updates_existing_sessions() {
    if !isolated_runtime(
        "identical_permission_save_retries_failed_reload_and_updates_existing_sessions",
    )
    .await
    {
        return;
    }
    let mut fixture = Fixture::with_config(json!({
        "permission": {"path": {"workspace": "readonly", "external": "deny"}}
    }))
    .await;
    let workspace = fixture
        .command(json!({"method":"create_workspace","params":{
            "path":fixture.directory.path().join("workspace")
        }}))
        .await;
    let session = fixture
        .command(json!({"method":"create_session","params":{
            "workspace_id":workspace["data"]["id"], "title":"Created before settings reload"
        }}))
        .await;
    let project_session = session["data"]["id"].as_i64().unwrap();
    let global_session = fixture
        .application
        .ensure_bot_session()
        .await
        .unwrap()
        .session_id;
    for session in [project_session, global_session] {
        assert_session_path_modes(&fixture.application, session, "readonly", "deny").await;
    }
    let initial_generation = fixture
        .application
        .runtime_snapshot_summary()
        .await
        .generation;
    let control = Arc::new(FailFirstReload {
        inner: fixture.application.runtime_control.clone(),
        attempts: AtomicUsize::new(0),
    });
    fixture.application.runtime_control = control.clone();

    // The actual settings handler persists first. A failed activation must not
    // publish new permissions, but its file is now identical to a retry's body.
    assert!(
        fixture
            .application
            .command_settings(permission_save())
            .await
            .is_err()
    );
    assert_eq!(control.attempts.load(Ordering::SeqCst), 1);
    assert_eq!(
        fixture
            .application
            .runtime_snapshot_summary()
            .await
            .generation,
        initial_generation
    );
    let config_path = fixture.directory.path().join("agena.json");
    let saved_bytes = std::fs::read(&config_path).unwrap();
    let saved: Value = serde_json::from_slice(&saved_bytes).unwrap();
    assert_eq!(
        saved["permission"]["path"],
        json!({
            "workspace":"readwrite", "external":"readonly"
        })
    );
    for session in [project_session, global_session] {
        assert_session_path_modes(&fixture.application, session, "readonly", "deny").await;
    }

    let retry = fixture
        .application
        .command_settings(permission_save())
        .await
        .unwrap();
    assert_eq!(retry["changed"], false);
    assert_eq!(retry["reload_required"], true);
    assert_eq!(control.attempts.load(Ordering::SeqCst), 2);
    assert!(retry["reload"]["generation"].as_u64().unwrap() > initial_generation);
    assert_eq!(std::fs::read(&config_path).unwrap(), saved_bytes);
    let effective = fixture.application.config_json_sources().unwrap().effective;
    assert_eq!(effective["permission"]["path"]["workspace"], "readwrite");
    assert_eq!(effective["permission"]["path"]["external"], "readonly");
    for session in [project_session, global_session] {
        assert_session_path_modes(&fixture.application, session, "readwrite", "readonly").await;
    }
    fixture.runtime.shutdown_and_wait().await.unwrap();
}

fn local_provider() -> Value {
    json!({
        "endpoint": {"base_url": "https://relay.invalid"},
        "auth": {"method": "core.none", "config": {}},
        "adapters": {"openai_responses": {
            "enabled": true,
            "model_discovery": "configured_only",
            "models": {"relay-model": {}}
        }}
    })
}

fn api_key_flow(target_provider_id: &str, staged: bool) -> ProviderAuthFlowStartRequest {
    ProviderAuthFlowStartRequest {
        method_id: AuthMethodId::core_api_key(),
        flow_id: "api_key".to_owned(),
        config: Default::default(),
        form_values: Default::default(),
        redirect_uri: None,
        target_provider_id: Some(target_provider_id.to_owned()),
        staged,
    }
}

fn api_key_form() -> std::collections::BTreeMap<String, Value> {
    [("api_key".to_owned(), json!("fixture-api-key"))].into()
}

fn completed_credential(value: Value) -> ProviderAuthCredentialResource {
    assert!(!value.to_string().contains("fixture-api-key"));
    let flow: ProviderAuthFlowResponse = serde_json::from_value(value).unwrap();
    let PublicAuthFlowStep::Completed {
        credential_id,
        summary,
    } = flow.step
    else {
        panic!("expected completed auth flow");
    };
    let credential = flow.credential.unwrap();
    assert_eq!(credential.credential_id, credential_id);
    assert_eq!(credential.summary, summary);
    assert_eq!(credential.method_id, flow.method_id);
    credential
}

#[tokio::test]
async fn provider_auth_dispatch_promotes_staged_credentials_and_preserves_shared_bindings() {
    if !isolated_runtime(
        "provider_auth_dispatch_promotes_staged_credentials_and_preserves_shared_bindings",
    )
    .await
    {
        return;
    }
    let fixture = Fixture::with_config(json!({"providers": {"relay": local_provider()}})).await;
    let app = &fixture.application;
    let initial_generation = app.runtime_snapshot_summary().await.generation;

    let methods = fixture
        .management_query(ManagementQuery::Auth(AuthQuery::Methods))
        .await;
    assert_eq!(methods, json!(app.list_provider_auth_methods()));
    assert!(
        methods["methods"]
            .as_array()
            .unwrap()
            .iter()
            .any(|method| method["id"] == "core.api_key")
    );
    let mut staged_flow = api_key_flow("relay", true);
    staged_flow.form_values = api_key_form();
    let staged = completed_credential(
        fixture
            .management_command(ManagementCommand::Auth(AuthCommand::StartFlow(staged_flow)))
            .await
            .unwrap(),
    );
    let credential_id = staged.credential_id.clone();
    assert!(matches!(
        staged.state,
        CredentialLifecycleState::Staged { .. }
    ));
    assert!(staged.bound_providers.is_empty());
    assert_eq!(
        fixture.saved_config()["providers"]["relay"]["auth"],
        json!({"method": "core.none", "config": {}})
    );
    assert_eq!(
        app.runtime_snapshot_summary().await.generation,
        initial_generation
    );

    let mut draft = app.get_provider_studio_draft(Some("relay")).unwrap();
    draft.auth.method = AuthMethodId::core_api_key();
    draft.auth.credential_id = Some(credential_id.clone());
    draft.auth.credential_summary = Some(staged.summary.clone());
    draft
        .auth
        .config
        .insert("env_var".to_owned(), json!("AGENATEST_UNUSED_KEY"));
    draft.endpoint.protocol_paths.openai = "/relay/v1".to_owned();
    draft.network.request_timeout_secs = 45;
    draft.dialect =
        Some(serde_json::from_value(json!({"request_rules": {"force_stream": true}})).unwrap());
    let request: ProviderStudioSaveDraftRequest =
        serde_json::from_value(json!({"draft": draft})).unwrap();
    let before = fixture.saved_config();
    let mut invalid = request.clone();
    invalid
        .draft
        .auth
        .config
        .insert("env_var".to_owned(), json!(false));
    let error = fixture
        .management_command(ManagementCommand::Providers(ProviderCommand::SaveDraft(
            invalid,
        )))
        .await
        .unwrap_err();
    let validation = error
        .provider_studio_validation_response()
        .unwrap()
        .validation;
    assert_eq!(validation.field, ProviderStudioValidationField::AuthConfig);
    assert_eq!(validation.path.as_deref(), Some("/env_var"));
    let mut sensitive = request.clone();
    sensitive
        .draft
        .auth
        .config
        .insert("refresh_token".to_owned(), json!("fixture-api-key"));
    let Err(ProviderStudioSaveError::Validation(validation)) =
        app.save_provider_studio_draft(sensitive).await
    else {
        panic!("expected sensitive auth config to be rejected");
    };
    assert_eq!(validation.field, ProviderStudioValidationField::AuthConfig);
    assert_eq!(fixture.saved_config(), before);
    assert_eq!(
        app.get_provider_auth_credential(&credential_id)
            .await
            .unwrap(),
        staged
    );

    let expected = json!({"kind": "provider_draft_saved", "provider_id": "relay", "promoted_credential_id": credential_id});
    for _ in 0..2 {
        assert_eq!(
            fixture
                .management_command(ManagementCommand::Providers(ProviderCommand::SaveDraft(
                    request.clone()
                ),))
                .await
                .unwrap(),
            expected
        );
    }
    let saved = fixture.saved_config();
    let relay = &saved["providers"]["relay"];
    assert_eq!(relay.as_object().unwrap().len(), 6);
    assert_eq!(
        relay["auth"],
        json!({
            "method": "core.api_key", "credential_id": credential_id, "config": {"env_var": "AGENATEST_UNUSED_KEY"}
        })
    );
    assert_eq!(relay["endpoint"]["protocol_paths"]["openai"], "/relay/v1");
    assert_eq!(relay["network"]["request_timeout_secs"], 45);
    assert_eq!(relay["dialect"]["request_rules"]["force_stream"], true);
    assert_eq!(
        relay["adapters"]["openai_responses"]["model_discovery"],
        "configured_only"
    );
    assert!(!saved.to_string().contains("fixture-api-key"));
    assert!(app.runtime_snapshot_summary().await.generation > initial_generation);
    let active = app
        .get_provider_auth_credential(&credential_id)
        .await
        .unwrap();
    assert_eq!(active.state, CredentialLifecycleState::Active);
    assert_eq!(active.bound_providers, ["relay"]);
    assert_eq!(
        fixture
            .management_query(ManagementQuery::Auth(AuthQuery::GetCredential {
                credential_id: credential_id.clone(),
            }))
            .await,
        json!(active),
    );
    assert_eq!(
        fixture
            .management_query(ManagementQuery::Auth(AuthQuery::ListCredentials))
            .await,
        json!({"credentials": [active]}),
    );
    let refresh_error = fixture
        .management_command(ManagementCommand::Auth(AuthCommand::RefreshCredential {
            credential_id: credential_id.clone(),
        }))
        .await
        .unwrap_err();
    assert_eq!(
        refresh_error.failure.category,
        FailureCategory::InvalidInput
    );

    let mut duplicate = request;
    duplicate.draft.provider_id = "shared-relay".to_owned();
    duplicate.draft.source_provider_id = None;
    duplicate.selected_adapter_ids = vec!["openai_responses".to_owned()];
    app.save_provider_studio_draft(duplicate).await.unwrap();
    for provider_id in ["relay", "shared-relay"] {
        assert_eq!(
            fixture
                .management_command(ManagementCommand::Providers(
                    ProviderCommand::DeleteProvider(ProviderStudioDeleteProviderRequest {
                        provider_id: provider_id.to_owned(),
                        delete_credential: true
                    },)
                ))
                .await
                .unwrap(),
            json!({"kind": "provider_deleted", "provider_id": provider_id})
        );
        assert!(
            fixture.saved_config()["providers"]
                .get(provider_id)
                .is_none()
        );
        if provider_id == "relay" {
            assert_eq!(
                app.get_provider_auth_credential(&credential_id)
                    .await
                    .unwrap()
                    .bound_providers,
                ["shared-relay"]
            );
        }
    }
    let error = dispatch_query(
        app,
        ManagementQuery::Auth(AuthQuery::GetCredential { credential_id }).into(),
    )
    .await
    .unwrap_err();
    assert_eq!(error.failure.category, FailureCategory::NotFound);
    fixture.runtime.shutdown_and_wait().await.unwrap();
}

#[tokio::test]
async fn active_auth_flow_dispatch_binds_only_a_saved_target_and_reloads() {
    if !isolated_runtime("active_auth_flow_dispatch_binds_only_a_saved_target_and_reloads").await {
        return;
    }
    let fixture = Fixture::with_config(json!({"providers": {"relay": local_provider()}})).await;
    let app = &fixture.application;
    let before = fixture.saved_config();
    let initial_generation = app.runtime_snapshot_summary().await.generation;

    let start = ManagementCommand::Auth(AuthCommand::StartFlow(api_key_flow("relay", false)));
    let pending: ProviderAuthFlowResponse =
        serde_json::from_value(fixture.management_command(start.clone()).await.unwrap()).unwrap();
    assert!(matches!(
        pending.step,
        PublicAuthFlowStep::PromptForm { .. }
    ));
    let cancel = ManagementCommand::Auth(AuthCommand::CancelFlow {
        flow_id: pending.flow_id,
    });
    assert_eq!(
        fixture.management_command(cancel.clone()).await.unwrap(),
        true
    );
    assert_eq!(fixture.management_command(cancel).await.unwrap(), false);
    assert_eq!(fixture.saved_config(), before);

    let pending: ProviderAuthFlowResponse =
        serde_json::from_value(fixture.management_command(start).await.unwrap()).unwrap();
    assert!(matches!(
        pending.step,
        PublicAuthFlowStep::PromptForm { .. }
    ));
    assert!(pending.credential.is_none());
    let continued = completed_credential(
        fixture
            .management_command(ManagementCommand::Auth(AuthCommand::ContinueFlow {
                flow_id: pending.flow_id,
                request: ProviderAuthFlowContinueRequest {
                    form_values: api_key_form(),
                    callback_url: None,
                    code: None,
                    state: None,
                    poll: false,
                },
            }))
            .await
            .unwrap(),
    );
    assert_eq!(continued.state, CredentialLifecycleState::Active);
    assert_eq!(continued.bound_providers, ["relay"]);
    assert_eq!(
        fixture.saved_config()["providers"]["relay"]["auth"],
        json!({
            "method": "core.api_key", "credential_id": continued.credential_id, "config": {}
        })
    );
    let bound_generation = app.runtime_snapshot_summary().await.generation;
    assert!(bound_generation > initial_generation);

    assert_eq!(
        fixture
            .management_command(ManagementCommand::Auth(AuthCommand::DeleteCredential {
                credential_id: continued.credential_id,
            }))
            .await
            .unwrap(),
        true
    );
    let delete_generation = app.runtime_snapshot_summary().await.generation;
    assert!(delete_generation > bound_generation);
    let providers = app.list_providers();
    let relay = providers
        .iter()
        .find(|provider| provider.provider_id == "relay")
        .unwrap();
    let ProviderAvailabilityStatus::Unavailable { reason } = &relay.availability else {
        panic!("expected the provider to be unavailable after credential deletion");
    };
    assert!(reason.contains("missing or expired"));

    let mut immediate = api_key_flow("relay", false);
    immediate.form_values = api_key_form();
    let completed = completed_credential(
        fixture
            .management_command(ManagementCommand::Auth(AuthCommand::StartFlow(
                immediate.clone(),
            )))
            .await
            .unwrap(),
    );
    assert_eq!(completed.bound_providers, ["relay"]);
    assert_eq!(
        fixture.saved_config()["providers"]["relay"]["auth"]["credential_id"],
        json!(completed.credential_id)
    );
    let immediate_generation = app.runtime_snapshot_summary().await.generation;
    assert!(immediate_generation > delete_generation);

    let saved = fixture.saved_config();
    immediate.target_provider_id = Some("future-relay".to_owned());
    let unbound = completed_credential(json!(
        app.start_provider_auth_flow(immediate).await.unwrap()
    ));
    assert!(unbound.bound_providers.is_empty());
    assert_eq!(fixture.saved_config(), saved);
    assert_eq!(
        app.runtime_snapshot_summary().await.generation,
        immediate_generation
    );
    fixture.runtime.shutdown_and_wait().await.unwrap();
}

#[tokio::test]
async fn provider_studio_dispatch_keeps_shared_model_and_validation_fields() {
    if !isolated_runtime("provider_studio_dispatch_keeps_shared_model_and_validation_fields").await
    {
        return;
    }
    let mut relay = local_provider();
    relay["adapters"]["openai_responses"]["models"]["relay-model"] = json!({
        "catalog_model_id": "catalog-model", "display_name": "Route label",
    });
    let mut degraded = local_provider();
    degraded["auth"]["method"] = json!("test.disabled_gateway");
    let fixture = Fixture::with_catalog(
        json!({"providers": {"relay": relay, "unavailable": degraded}}),
        Some(json!({"models": {"catalog-model": {"display_name": "Catalog label", "context_window_tokens": 4096}}})),
    ).await;
    let app = &fixture.application;
    let listed = dispatch_query(app, Query::ListProviders).await.unwrap();
    let listed = json!(listed);
    assert_eq!(listed["data"], json!(app.list_providers()));
    assert_eq!(listed["data"][0]["auth_method"], "core.none");
    assert_eq!(
        listed["data"][0]["availability"],
        json!({"state": "available"})
    );
    assert_eq!(listed["data"][1]["auth_method"], "test.disabled_gateway");
    assert_eq!(listed["data"][1]["availability"]["state"], "unavailable");
    assert!(
        listed["data"][1]["availability"]["reason"]
            .as_str()
            .unwrap()
            .contains("test.disabled_gateway")
    );

    let configured = fixture
        .management_query(ManagementQuery::Providers(
            ProviderQuery::ConfiguredAdapterModels {
                provider_id: "relay".to_owned(),
            },
        ))
        .await;
    assert_eq!(
        configured,
        json!(app.list_configured_provider_adapter_models("relay"))
    );
    assert_eq!(configured["provider_id"], "relay");
    assert_eq!(
        configured["adapters"][0]["models"][0]["pinned_catalog_model_id"],
        "catalog-model"
    );

    let draft = app.get_provider_studio_draft(Some("relay")).unwrap();
    assert_eq!(
        fixture
            .management_query(ManagementQuery::Providers(ProviderQuery::Draft {
                provider_id: Some("relay".to_owned()),
            }))
            .await,
        json!(draft)
    );
    let model_draft = ProviderStudioModelDraftRequest {
        draft: draft.clone(),
        adapter_id: "openai_responses".to_owned(),
        model_id: "relay-model".to_owned(),
        provider_model: None,
    };
    let direct = app
        .get_provider_studio_model_draft(model_draft.clone())
        .await
        .unwrap();
    assert_eq!(direct.catalog_model_id.as_deref(), Some("catalog-model"));
    assert_eq!(
        direct.catalog_defaults.as_ref().unwrap()["display_name"],
        "Catalog label"
    );
    assert_eq!(direct.value["display_name"], "Route label");
    assert_eq!(
        fixture
            .management_query(ManagementQuery::Providers(ProviderQuery::ModelDraft(
                model_draft
            )))
            .await,
        json!(direct),
    );
    let template = ProviderStudioCatalogTemplateRequest {
        provider_id: Some("relay".to_owned()),
        model_id: Some("relay-model".to_owned()),
        catalog_model_id: "catalog-model".to_owned(),
        model_value: json!({"display_name": "Route override"}),
        clear: false,
    };
    let direct = app
        .apply_provider_studio_catalog_template(template.clone())
        .unwrap();
    assert_eq!(direct.catalog_model_id.as_deref(), Some("catalog-model"));
    assert_eq!(
        direct.catalog_defaults.as_ref().unwrap()["context_window_tokens"],
        4096
    );
    assert_eq!(direct.value["catalog_model_id"], "catalog-model");
    assert_eq!(
        fixture
            .management_query(ManagementQuery::Providers(ProviderQuery::CatalogTemplate(
                template
            )))
            .await,
        json!(direct),
    );

    let before = fixture.saved_config();
    let generation = app.runtime_snapshot_summary().await.generation;
    let mut invalid = draft;
    invalid.endpoint.base_url = Some("file:///invalid".to_owned());
    let invalid: ProviderStudioSaveDraftRequest =
        serde_json::from_value(json!({"draft": invalid})).unwrap();
    let Err(ProviderStudioSaveError::Validation(expected)) =
        app.save_provider_studio_draft(invalid.clone()).await
    else {
        panic!("expected an endpoint validation problem");
    };
    assert_eq!(
        expected.field,
        ProviderStudioValidationField::EndpointBaseUrl
    );
    assert_eq!(expected.path.as_deref(), Some("/endpoint/base_url"));
    let error = fixture
        .management_command(ManagementCommand::Providers(ProviderCommand::SaveDraft(
            invalid,
        )))
        .await
        .unwrap_err();
    assert_eq!(error.failure.category, FailureCategory::InvalidInput);
    assert_eq!(
        error
            .provider_studio_validation_response()
            .unwrap()
            .validation,
        expected
    );
    assert_eq!(fixture.saved_config(), before);
    assert_eq!(app.runtime_snapshot_summary().await.generation, generation);
    fixture.runtime.shutdown_and_wait().await.unwrap();
}
