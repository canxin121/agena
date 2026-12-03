//! Exercise the public HTTP routes against the backend installed for HostClient.
#![cfg(feature = "http")]

use agena_api::{
    commands::Command,
    management::{
        AuthCommand, AuthQuery, ManagementCommand, ManagementQuery, ModelCatalogQuery,
        ProviderCommand, ProviderQuery,
        provider::{
            ProviderAuthFlowResponse, ProviderStudioSaveResult,
            ProviderStudioSaveValidationResponse, ProviderStudioValidationField,
            PublicAuthFlowStep,
        },
    },
    queries::{ListProviderModelsParams, ListSavedProviderAdapterModelsParams, Query},
};
use agena_api_server::{AppState, router};
use agena_application::Application;
use agena_notification::model::{
    ActionTarget, Notification, NotificationAction, NotificationKind, NotificationScope,
    NotificationSeverity, NotificationSource, NotificationSurface,
};
use axum::{
    Router,
    body::{Body, to_bytes},
    http::{Method, Request, StatusCode},
};
use serde_json::{Value, from_value, json};
use tower::ServiceExt;

struct Fixture {
    application: Application,
    runtime: agena_runtime::RuntimeBootstrapResult,
    router: Router,
    _directory: tempfile::TempDir,
}

impl Fixture {
    async fn new() -> Self {
        Self::with_providers(json!({})).await
    }

    async fn isolated_providers(test_name: &str, providers: Value) -> Option<Self> {
        // Provider secrets use the process-wide storage root.
        const CHILD: &str = "AGENA_PROVIDER_STUDIO_PARITY_CHILD";
        if std::env::var(CHILD).as_deref() == Ok(test_name) {
            return Some(Self::with_providers(providers).await);
        }
        let directory = tempfile::tempdir().unwrap();
        let aws_config = directory.path().join("aws-config");
        let aws_credentials = directory.path().join("aws-credentials");
        std::fs::write(&aws_config, "[profile config-fixture]\n").unwrap();
        std::fs::write(&aws_credentials, "[credentials-fixture]\n").unwrap();
        let mut command = tokio::process::Command::new(std::env::current_exe().unwrap());
        command
            .args(["--exact", test_name, "--nocapture"])
            .env(CHILD, test_name)
            .env("AGENA_DATA_DIR", directory.path().join("managed"))
            .env("AGENA_DISABLE_PUBLIC_MODEL_CATALOG_SOURCES", "1")
            .env("AWS_CONFIG_FILE", aws_config)
            .env("AWS_SHARED_CREDENTIALS_FILE", aws_credentials)
            .current_dir(directory.path())
            .kill_on_drop(true);
        let output = tokio::time::timeout(std::time::Duration::from_secs(60), command.output())
            .await
            .expect("isolated provider test timed out")
            .unwrap();
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            output.status.success() && stdout.contains("1 passed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
        None
    }

    async fn with_providers(providers: Value) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        std::fs::create_dir(root.join("workspace")).unwrap();
        let plugins = agena_bundled_plugins::plugins::sources::bundled_plugin_entries()
            .into_keys()
            .map(|id| (id, json!({"enabled": false, "package": {"kind": "static"}})))
            .collect::<serde_json::Map<String, Value>>();
        std::fs::write(
            root.join("agena.json"),
            serde_json::to_vec(&json!({"plugins": {"list": plugins}, "providers": providers}))
                .unwrap(),
        )
        .unwrap();
        let (application, runtime) =
            Application::bootstrap(agena_runtime::RuntimeBootstrapRequest {
                workspace_root: Some(root.join("workspace")),
                config_path: Some(root.join("agena.json")),
                database_path: Some(root.join("test.sqlite")),
                automatic_maintenance: Some(false),
                ..Default::default()
            })
            .await
            .unwrap();
        let router = router(AppState::from_application(application.clone()));
        Self {
            application,
            runtime,
            router,
            _directory: directory,
        }
    }

    async fn http(&self, method: Method, path: &str, input: Option<Value>) -> (StatusCode, Value) {
        let mut request = Request::builder().method(method).uri(path);
        let body = if let Some(input) = input {
            request = request.header("content-type", "application/json");
            Body::from(serde_json::to_vec(&input).unwrap())
        } else {
            Body::empty()
        };
        let response = self
            .router
            .clone()
            .oneshot(request.body(body).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let body = to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        if status == StatusCode::NO_CONTENT {
            assert!(body.is_empty(), "{path} returned a body with 204");
        }
        let value = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap_or_else(|error| {
                panic!(
                    "invalid HTTP JSON ({status}): {error}; {}",
                    String::from_utf8_lossy(&body)
                )
            })
        };
        (status, value)
    }

    async fn http_ok(&self, method: Method, path: &str, input: Option<Value>) -> Value {
        let (status, actual) = self.http(method, path, input).await;
        assert_eq!(status, StatusCode::OK, "{path}: {actual}");
        actual
    }

    async fn assert_query_parity(
        &self,
        method: Method,
        path: &str,
        input: Option<Value>,
        query: Query,
    ) -> Value {
        let actual = self.http_ok(method, path, input).await;
        let operation = self.query(json!(query)).await;
        assert_eq!(actual, operation["data"], "{path}");
        actual
    }

    async fn http_management_command(&self, command: ManagementCommand) -> Value {
        let result = self
            .http_ok(
                Method::POST,
                "/api/v1/commands",
                Some(json!(Command::from(command))),
            )
            .await;
        assert_eq!(result["result"], "data");
        result["data"].clone()
    }

    fn saved_config(&self) -> Value {
        serde_json::from_slice(&std::fs::read(self._directory.path().join("agena.json")).unwrap())
            .unwrap()
    }

    async fn query(&self, request: Value) -> Value {
        let backend = self
            .runtime
            .application_services()
            .session_api_backend
            .backend()
            .unwrap();
        let query: Query = serde_json::from_value(request.clone()).unwrap();
        let expected = backend.query(query).await.unwrap();
        let (status, actual) = self
            .http(Method::POST, "/api/v1/queries", Some(request))
            .await;
        assert_eq!(status, StatusCode::OK, "{actual}");
        assert_eq!(
            actual, expected,
            "HTTP and Host backend must return the same resource envelope"
        );
        actual
    }

    async fn command(&self, request: Value) -> Value {
        let backend = self
            .runtime
            .application_services()
            .session_api_backend
            .backend()
            .unwrap();
        let command: Command = serde_json::from_value(request).unwrap();
        backend.command(command).await.unwrap()
    }

    async fn close(self) {
        self.runtime.shutdown_and_wait().await.unwrap();
    }

    async fn conditional_workspaces(&self, etag: Option<&str>) -> (StatusCode, String, Value) {
        self.conditional_get("/api/v1/workspaces", etag).await
    }

    async fn conditional_get(&self, path: &str, etag: Option<&str>) -> (StatusCode, String, Value) {
        let mut request = Request::builder().uri(path);
        if let Some(etag) = etag {
            request = request.header("if-none-match", etag);
        }
        let response = self
            .router
            .clone()
            .oneshot(request.body(Body::empty()).unwrap())
            .await
            .unwrap();
        let status = response.status();
        let etag = response
            .headers()
            .get("etag")
            .expect("conditional resource reads carry a revision")
            .to_str()
            .unwrap()
            .to_owned();
        let body = to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap();
        let data = if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body).unwrap()
        };
        (status, etag, data)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.runtime.shutdown();
    }
}

fn business(method: &str, params: Value) -> Value {
    json!({"method": "business", "params": {"method": method, "params": params}})
}

fn extended_session(method: &str, params: Value) -> Value {
    json!({"method": "extended_session", "params": {"method": method, "params": params}})
}

fn assert_same_problem(mut rest: Value, mut operation: Value) {
    // Each request gets its own failure ID.
    for response in [&mut rest, &mut operation] {
        assert!(
            response["problem"]
                .as_object_mut()
                .unwrap()
                .remove("id")
                .is_some()
        );
    }
    assert_eq!(rest, operation);
}

fn local_providers() -> Value {
    json!({
        "fixture": {
            "endpoint": {"base_url": "http://127.0.0.1:1"},
            "auth": {"method": "core.none"},
            "adapters": {
                "openai_responses": {
                    "enabled": true,
                    "model_discovery": "configured_only",
                    "user_agent": "stored/1.0",
                    "models": {"fixture-model": {"display_name": "Fixture model"}}
                },
                "openai_chat_completions": {
                    "enabled": false,
                    "model_discovery": "configured_only",
                    "user_agent": ""
                }
            }
        }
    })
}

#[tokio::test]
async fn provider_auth_rest_and_operations_share_credential_and_flow_lifecycle() {
    let Some(fixture) = Fixture::isolated_providers(
        "provider_auth_rest_and_operations_share_credential_and_flow_lifecycle",
        json!({}),
    )
    .await
    else {
        return;
    };

    let methods = fixture
        .assert_query_parity(
            Method::GET,
            "/api/v1/provider-auth/methods",
            None,
            ManagementQuery::Auth(AuthQuery::Methods).into(),
        )
        .await;
    assert!(methods["methods"].as_array().unwrap().iter().any(|method| {
        method["id"] == "builtin.aws_sigv4" && method["supports_refresh"] == true
    }));
    let credentials_path = "/api/v1/provider-auth/credentials";
    let list_credentials = || ManagementQuery::Auth(AuthQuery::ListCredentials).into();
    assert_eq!(
        fixture
            .assert_query_parity(Method::GET, credentials_path, None, list_credentials())
            .await,
        json!({"credentials": []}),
    );

    // The AWS static credential form and its refresh run locally.
    let start_path = "/api/v1/provider-auth/flows/start";
    let start = json!({"method_id": "builtin.aws_sigv4", "flow_id": "static_keys"});
    let start_operation =
        || ManagementCommand::Auth(AuthCommand::StartFlow(from_value(start.clone()).unwrap()));
    let started = fixture
        .http_ok(Method::POST, start_path, Some(start.clone()))
        .await;
    let mut operation_started = fixture.http_management_command(start_operation()).await;
    let rest_flow_id = started["flow_id"].as_str().unwrap();
    let operation_flow_id = operation_started["flow_id"].as_str().unwrap().to_owned();
    assert_ne!(rest_flow_id, operation_flow_id);
    assert_eq!(started["step"]["kind"], "prompt_form");
    operation_started["flow_id"] = json!(rest_flow_id);
    assert_eq!(started, operation_started);

    let form = json!({"form_values": {
        "access_key_id": "dummy-access-key",
        "secret_access_key": "dummy-secret-key",
    }});
    let continued = fixture
        .http_ok(
            Method::POST,
            &format!("/api/v1/provider-auth/flows/{rest_flow_id}/continue"),
            Some(form.clone()),
        )
        .await;
    let operation_continued = fixture
        .http_management_command(ManagementCommand::Auth(AuthCommand::ContinueFlow {
            flow_id: operation_flow_id.clone(),
            request: from_value(form).unwrap(),
        }))
        .await;
    let completed_credential = |response: Value, flow_id: &str| {
        assert!(!response.to_string().contains("dummy-secret-key"));
        let response: ProviderAuthFlowResponse = from_value(response).unwrap();
        assert_eq!(response.flow_id, flow_id);
        assert_eq!(response.method_id.as_ref(), "builtin.aws_sigv4");
        let PublicAuthFlowStep::Completed {
            credential_id,
            summary,
        } = response.step
        else {
            panic!("expected a completed static credential form");
        };
        let credential = response.credential.unwrap();
        assert_eq!(credential.credential_id, credential_id);
        assert_eq!(credential.summary, summary);
        assert_eq!(credential.method_id, response.method_id);
        assert!(credential.refresh_supported);
        credential
    };
    let credential = completed_credential(continued, rest_flow_id);
    let operation_credential = completed_credential(operation_continued, &operation_flow_id);
    assert_eq!(credential.summary, operation_credential.summary);
    let credential_id = credential.credential_id.clone();
    let credential_path = format!("{credentials_path}/{credential_id}");
    let get_credential = || -> Query {
        ManagementQuery::Auth(AuthQuery::GetCredential {
            credential_id: credential_id.clone(),
        })
        .into()
    };
    assert_eq!(
        fixture
            .assert_query_parity(Method::GET, &credential_path, None, get_credential())
            .await,
        json!(credential),
    );
    let listed = fixture
        .assert_query_parity(Method::GET, credentials_path, None, list_credentials())
        .await;
    let listed = listed["credentials"].as_array().unwrap();
    assert_eq!(listed.len(), 2);
    assert!(listed.contains(&json!(credential)) && listed.contains(&json!(operation_credential)));

    let refresh_path = format!("{credential_path}/refresh");
    let refreshed = fixture.http_ok(Method::POST, &refresh_path, None).await;
    let operation_refreshed = fixture
        .http_management_command(ManagementCommand::Auth(AuthCommand::RefreshCredential {
            credential_id: credential_id.clone(),
        }))
        .await;
    assert_eq!(refreshed, operation_refreshed);
    assert_eq!(refreshed["credential_id"], json!(credential_id));

    assert_eq!(
        fixture.http(Method::DELETE, &credential_path, None).await,
        (StatusCode::NO_CONTENT, Value::Null)
    );
    assert_eq!(
        fixture
            .http_management_command(ManagementCommand::Auth(AuthCommand::DeleteCredential {
                credential_id: operation_credential.credential_id,
            }))
            .await,
        true,
    );
    assert_eq!(
        fixture
            .http_management_command(ManagementCommand::Auth(AuthCommand::DeleteCredential {
                credential_id: credential_id.clone(),
            }))
            .await,
        false,
    );

    let (status, missing) = fixture
        .http(
            Method::POST,
            "/api/v1/queries",
            Some(json!(get_credential())),
        )
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(missing["problem"]["code"], "resource.not_found");
    for (method, path) in [
        (Method::GET, credential_path.as_str()),
        (Method::DELETE, credential_path.as_str()),
        (Method::POST, refresh_path.as_str()),
    ] {
        let (status, problem) = fixture.http(method, path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}: {problem}");
        assert_same_problem(problem, missing.clone());
    }
    for (method, suffix) in [
        (Method::GET, ""),
        (Method::DELETE, ""),
        (Method::POST, "/refresh"),
    ] {
        let path = format!("{credentials_path}/invalid%20id{suffix}");
        let (status, problem) = fixture.http(method, &path, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}: {problem}");
        assert_eq!(problem["problem"]["code"], "request.invalid");
    }

    let operation_started = fixture.http_management_command(start_operation()).await;
    let cancel = |flow_id: &str| {
        ManagementCommand::Auth(AuthCommand::CancelFlow {
            flow_id: flow_id.to_owned(),
        })
    };
    assert_eq!(
        fixture
            .http_management_command(cancel(operation_started["flow_id"].as_str().unwrap()))
            .await,
        true,
    );
    let started = fixture.http_ok(Method::POST, start_path, Some(start)).await;
    let flow_id = started["flow_id"].as_str().unwrap();
    let path = format!("/api/v1/provider-auth/flows/{flow_id}");
    assert_eq!(
        fixture.http(Method::DELETE, &path, None).await,
        (StatusCode::NO_CONTENT, Value::Null)
    );
    assert_eq!(
        fixture.http_management_command(cancel(flow_id)).await,
        false
    );
    assert_eq!(
        fixture.http(Method::DELETE, &path, None).await,
        (StatusCode::NO_CONTENT, Value::Null)
    );
    let (status, failed) = fixture
        .http(Method::POST, &format!("{path}/continue"), Some(json!({})))
        .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{failed}");
    assert_eq!(failed["problem"]["code"], "resource.not_found");

    let backend = fixture
        .runtime
        .application_services()
        .session_api_backend
        .backend()
        .unwrap();
    for (method_id, flow_id) in [
        ("unknown.method", "api_key"),
        ("core.api_key", "unknown_flow"),
    ] {
        let request = json!({"method_id": method_id, "flow_id": flow_id});
        let command = Command::from(ManagementCommand::Auth(AuthCommand::StartFlow(
            from_value(request.clone()).unwrap(),
        )));
        let failure = backend.command(command.clone()).await.unwrap_err();
        assert_eq!(
            failure.category,
            agena_failure::FailureCategory::InvalidInput
        );

        let (status, failed) = fixture.http(Method::POST, start_path, Some(request)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{failed}");
        assert_eq!(failed["problem"]["code"], "request.invalid");
        assert_eq!(failed["problem"]["code"], failure.code.as_str());

        let (status, operation_failed) = fixture
            .http(Method::POST, "/api/v1/commands", Some(json!(command)))
            .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{operation_failed}");
        assert_same_problem(failed, operation_failed);
    }

    assert_eq!(
        fixture
            .assert_query_parity(Method::GET, credentials_path, None, list_credentials())
            .await,
        json!({"credentials": []}),
    );
    fixture.close().await;
}

#[tokio::test]
async fn provider_and_studio_reads_match_operations() {
    let Some(fixture) = Fixture::isolated_providers(
        "provider_and_studio_reads_match_operations",
        local_providers(),
    )
    .await
    else {
        return;
    };
    let listed = fixture
        .assert_query_parity(Method::GET, "/api/v1/providers", None, Query::ListProviders)
        .await;
    assert_eq!(listed[0]["provider_id"], "fixture");
    let profiles = fixture
        .assert_query_parity(
            Method::GET,
            "/api/v1/providers/aws-profiles",
            None,
            ManagementQuery::Providers(ProviderQuery::AwsProfiles).into(),
        )
        .await;
    assert_eq!(
        profiles,
        json!({"profiles": ["config-fixture", "credentials-fixture"]})
    );

    let provider_id = "fixture".to_owned();
    let models_path = "/api/v1/providers/fixture/models";
    let models = fixture
        .assert_query_parity(
            Method::GET,
            models_path,
            None,
            Query::ListProviderModels(ListProviderModelsParams {
                provider_id: provider_id.clone(),
            }),
        )
        .await;
    assert_eq!(models["provider_id"], "fixture");
    assert_eq!(models["models"][0]["id"], "fixture-model");

    let adapter_ids = vec!["openai_responses".to_owned()];
    let saved = fixture
        .assert_query_parity(
            Method::POST,
            models_path,
            Some(json!({"adapter_ids": adapter_ids})),
            Query::ListSavedProviderAdapterModels(ListSavedProviderAdapterModelsParams {
                provider_id: provider_id.clone(),
                adapter_ids: adapter_ids.clone(),
            }),
        )
        .await;
    assert_eq!(saved["provider_id"], "fixture");
    assert_eq!(saved["adapters"].as_array().unwrap().len(), 1);
    assert_eq!(saved["adapters"][0]["models"][0]["id"], "fixture-model");

    let configured = fixture
        .assert_query_parity(
            Method::GET,
            "/api/v1/providers/fixture/configured-models",
            None,
            ManagementQuery::Providers(ProviderQuery::ConfiguredAdapterModels {
                provider_id: provider_id.clone(),
            })
            .into(),
        )
        .await;
    assert_eq!(configured["provider_id"], "fixture");
    assert_eq!(
        configured["adapters"][0]["adapter_id"],
        "openai_chat_completions"
    );
    assert_eq!(configured["adapters"][0]["enabled"], false);
    assert_eq!(
        configured["adapters"][1]["models"][0]["id"],
        "fixture-model"
    );

    let draft_path = "/api/v1/provider-studio/draft";
    let empty = fixture
        .assert_query_parity(
            Method::GET,
            draft_path,
            None,
            ManagementQuery::Providers(ProviderQuery::Draft { provider_id: None }).into(),
        )
        .await;
    assert_eq!(empty["provider_id"], "");
    let draft = fixture
        .assert_query_parity(
            Method::GET,
            "/api/v1/provider-studio/draft?provider_id=%20fixture%20",
            None,
            ManagementQuery::Providers(ProviderQuery::Draft {
                provider_id: Some(" fixture ".to_owned()),
            })
            .into(),
        )
        .await;
    assert_eq!(draft["source_provider_id"], "fixture");
    assert_eq!(
        draft["adapters"]["openai_responses"]["configured_user_agent"]["user_agent"],
        "stored/1.0"
    );

    let mut listing_draft = draft.clone();
    listing_draft["adapters"]["openai_responses"]["settings"] = json!({
        "model_discovery": "configured_only",
        "models": {"draft-model": {"display_name": "Unsaved model"}},
    });
    let listing_request = json!({"draft": listing_draft, "adapter_ids": adapter_ids});
    let listing = fixture
        .assert_query_parity(
            Method::POST,
            "/api/v1/provider-studio/draft/models",
            Some(listing_request.clone()),
            ManagementQuery::Providers(ProviderQuery::DraftModels(
                from_value(listing_request).unwrap(),
            ))
            .into(),
        )
        .await;
    assert_eq!(listing["provider_id"], "fixture");
    assert_eq!(listing["adapters"][0]["models"][0]["id"], "draft-model");

    let draft_request =
        json!({"draft": draft, "adapter_id": "openai_responses", "model_id": "fixture-model"});
    let model = fixture
        .assert_query_parity(
            Method::POST,
            "/api/v1/provider-studio/draft/model",
            Some(draft_request.clone()),
            ManagementQuery::Providers(ProviderQuery::ModelDraft(
                from_value(draft_request).unwrap(),
            ))
            .into(),
        )
        .await;
    assert_eq!(model["value"]["display_name"], "Fixture model");

    let refresh = fixture
        .http_ok(Method::POST, "/api/v1/model-catalog/refresh", None)
        .await;
    let task_id = refresh["task"]["id"].as_str().unwrap();
    let runtime = fixture.application.runtime_control();
    let task = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        loop {
            if let Some(task) = runtime
                .background_tasks()
                .into_iter()
                .find(|task| task.id == task_id && !task.is_running())
            {
                break task;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        task.status,
        agena_runtime::RuntimeBackgroundTaskStatus::Succeeded,
        "{task:?}"
    );

    let catalog = fixture
        .assert_query_parity(
            Method::GET,
            "/api/v1/model-catalog?q=fixture-model",
            None,
            ManagementQuery::ModelCatalog(ModelCatalogQuery::List {
                q: "fixture-model".to_owned(),
                origin: None,
                offset: 0,
                limit: None,
            })
            .into(),
        )
        .await;
    assert_eq!(catalog["items"][0]["model_id"], "fixture-model");
    let model_ids = vec!["fixture-model".to_owned()];
    let lookup = fixture
        .assert_query_parity(
            Method::POST,
            "/api/v1/model-catalog/lookup",
            Some(json!({"model_ids": model_ids})),
            ManagementQuery::ModelCatalog(ModelCatalogQuery::Lookup {
                model_ids: model_ids.clone(),
            })
            .into(),
        )
        .await;
    assert_eq!(lookup["items"], catalog["items"]);
    let matched = fixture
        .assert_query_parity(
            Method::POST,
            "/api/v1/model-catalog/match",
            Some(json!({"model_ids": model_ids})),
            ManagementQuery::ModelCatalog(ModelCatalogQuery::Match { model_ids }).into(),
        )
        .await;
    assert_eq!(matched["items"][0]["catalog"]["model_id"], "fixture-model");

    let template_path = "/api/v1/provider-studio/draft/model/catalog-template";
    let apply = json!({
        "provider_id": "fixture", "model_id": "fixture-model",
        "catalog_model_id": "fixture-model", "model_value": {"display_name": "Previous label", "enabled": false}
    });
    let model = fixture
        .assert_query_parity(
            Method::POST,
            template_path,
            Some(apply.clone()),
            ManagementQuery::Providers(ProviderQuery::CatalogTemplate(from_value(apply).unwrap()))
                .into(),
        )
        .await;
    let mut model_value = model["value"].clone();
    assert_eq!(
        model_value,
        json!({"catalog_model_id": "fixture-model", "enabled": false})
    );
    assert_eq!(model["catalog_defaults"]["display_name"], "Fixture model");

    model_value["display_name"] = json!("Local label");
    let clear = json!({
        "provider_id": "fixture", "model_id": "fixture-model", "clear": true, "model_value": model_value,
    });
    let mut clear_operation = clear.clone();
    clear_operation["catalog_model_id"] = json!("");
    let cleared = fixture
        .assert_query_parity(
            Method::POST,
            template_path,
            Some(clear),
            ManagementQuery::Providers(ProviderQuery::CatalogTemplate(
                from_value(clear_operation).unwrap(),
            ))
            .into(),
        )
        .await;
    assert_eq!(
        cleared["value"],
        json!({"display_name": "Local label", "enabled": false})
    );
    assert_eq!(cleared["catalog_model_id"], "fixture-model");
    fixture.close().await;
}

#[tokio::test]
async fn provider_studio_validation_matches_operation_problems() {
    let Some(fixture) = Fixture::isolated_providers(
        "provider_studio_validation_matches_operation_problems",
        json!({}),
    )
    .await
    else {
        return;
    };
    let draft = fixture
        .http_ok(Method::GET, "/api/v1/provider-studio/draft", None)
        .await;
    let before = fixture.saved_config();
    let generation = fixture
        .application
        .runtime_snapshot_summary()
        .await
        .generation;

    for (adapter_id, user_agent, message) in [
        (
            "openai_responses",
            "client/é",
            "requires a nonempty User-Agent with printable ASCII or tabs",
        ),
        (
            "ollama",
            "client/1.0",
            "does not support a custom User-Agent",
        ),
    ] {
        let mut draft = draft.clone();
        draft["provider_id"] = json!("test-provider");
        draft["adapters"] = json!({ (adapter_id): {"user_agent_edit": {
            "mode": "custom",
            "user_agent": user_agent,
        }} });
        let request = json!({ "draft": draft, "adapter_ids": [adapter_id] });
        let query = Query::from(ManagementQuery::Providers(ProviderQuery::DraftModels(
            from_value(request.clone()).unwrap(),
        )));
        let rest = fixture
            .http(
                Method::POST,
                "/api/v1/provider-studio/draft/models",
                Some(request),
            )
            .await;
        let operation = fixture
            .http(Method::POST, "/api/v1/queries", Some(json!(query)))
            .await;
        assert_eq!(rest.0, StatusCode::BAD_REQUEST, "{}", rest.1);
        assert_eq!(operation.0, rest.0, "{}", operation.1);
        let response: ProviderStudioSaveValidationResponse = from_value(rest.1.clone()).unwrap();
        assert_eq!(response.problem.code.as_str(), "request.invalid");
        assert_eq!(
            response.validation.field,
            ProviderStudioValidationField::UserAgent
        );
        assert_eq!(
            response.validation.path,
            Some(format!("/adapters/{adapter_id}/user_agent_edit"))
        );
        assert_eq!(
            response.validation.message,
            format!("adapter {adapter_id} {message}")
        );
        assert_same_problem(rest.1, operation.1);
    }

    let mut invalid = draft;
    invalid["provider_id"] = json!("invalid-provider");
    invalid["endpoint"]["base_url"] = json!("file:///invalid");
    let request = json!({"draft": invalid, "selected_adapter_ids": ["openai_responses"]});
    let command = Command::from(ManagementCommand::Providers(ProviderCommand::SaveDraft(
        from_value(request.clone()).unwrap(),
    )));
    let rest = fixture
        .http(Method::POST, "/api/v1/provider-studio/save", Some(request))
        .await;
    let operation = fixture
        .http(Method::POST, "/api/v1/commands", Some(json!(command)))
        .await;
    assert_eq!(rest.0, StatusCode::BAD_REQUEST, "{}", rest.1);
    assert_eq!(operation.0, rest.0, "{}", operation.1);
    let response: ProviderStudioSaveValidationResponse = from_value(rest.1.clone()).unwrap();
    assert_eq!(response.problem.code.as_str(), "request.invalid");
    assert_eq!(
        response.validation.field,
        ProviderStudioValidationField::EndpointBaseUrl
    );
    assert_eq!(
        response.validation.path.as_deref(),
        Some("/endpoint/base_url")
    );
    assert_same_problem(rest.1, operation.1);
    assert_eq!(fixture.saved_config(), before);
    assert_eq!(
        fixture
            .application
            .runtime_snapshot_summary()
            .await
            .generation,
        generation
    );
    fixture.close().await;
}

#[tokio::test]
async fn provider_studio_rest_and_operations_persist_the_same_edits() {
    let Some(fixture) = Fixture::isolated_providers(
        "provider_studio_rest_and_operations_persist_the_same_edits",
        local_providers(),
    )
    .await
    else {
        return;
    };
    let operations = Fixture::with_providers(local_providers()).await;
    let draft = fixture
        .http_ok(
            Method::GET,
            "/api/v1/provider-studio/draft?provider_id=fixture",
            None,
        )
        .await;
    let provider_id = "fixture".to_owned();
    let adapter_id = "openai_responses".to_owned();
    let model_id = "fixture-added".to_owned();
    assert!(
        draft["adapters"][&adapter_id]
            .get("user_agent_edit")
            .is_none()
    );
    let save_adapter = json!({
        "draft": draft,
        "adapter": {"adapter_id": adapter_id, "enabled": true, "models": [{"provider_id": provider_id, "id": model_id}]},
    });
    let mut edited = draft.clone();
    edited["adapters"][&adapter_id]["user_agent_edit"] =
        json!({"mode": "custom", "user_agent": "new/2.0"});
    let model_key = format!("{adapter_id}\u{1f}{model_id}");
    let save_draft = json!({
        "draft": edited,
        "adapter_models": [save_adapter["adapter"]],
        "selected_adapter_ids": [adapter_id, "openai_chat_completions"],
        "selected_model_keys": [model_key],
        "model_config_values": {(model_key): {"display_name": "Draft override"}},
    });
    let save_model = json!({
        "draft": draft, "adapter_id": adapter_id, "model_id": model_id, "value": {"display_name": "Saved override"},
    });
    let delete_model = json!({"draft": draft, "adapter_id": adapter_id, "model_id": model_id});
    let delete_adapter = json!({"draft": draft, "adapter_id": "openai_chat_completions"});
    let delete_provider = json!({"provider_id": provider_id, "delete_credential": false});
    for (route, body, command, result) in [
        (
            "save-adapter",
            save_adapter.clone(),
            ProviderCommand::SaveAdapter(from_value(save_adapter).unwrap()),
            ProviderStudioSaveResult::AdapterSaved {
                provider_id: provider_id.clone(),
                adapter_id: adapter_id.clone(),
            },
        ),
        (
            "save",
            save_draft.clone(),
            ProviderCommand::SaveDraft(from_value(save_draft).unwrap()),
            ProviderStudioSaveResult::ProviderDraftSaved {
                provider_id: provider_id.clone(),
                promoted_credential_id: None,
            },
        ),
        (
            "save-model",
            save_model.clone(),
            ProviderCommand::SaveModel(from_value(save_model).unwrap()),
            ProviderStudioSaveResult::ModelSaved {
                provider_id: provider_id.clone(),
                adapter_id: adapter_id.clone(),
                model_id: model_id.clone(),
            },
        ),
        (
            "delete-model",
            delete_model.clone(),
            ProviderCommand::DeleteModel(from_value(delete_model).unwrap()),
            ProviderStudioSaveResult::ModelDeleted {
                provider_id: provider_id.clone(),
                adapter_id: adapter_id.clone(),
                model_id: model_id.clone(),
            },
        ),
        (
            "delete-adapter",
            delete_adapter.clone(),
            ProviderCommand::DeleteAdapter(from_value(delete_adapter).unwrap()),
            ProviderStudioSaveResult::AdapterDeleted {
                provider_id: provider_id.clone(),
                adapter_id: "openai_chat_completions".to_owned(),
            },
        ),
        (
            "delete-provider",
            delete_provider.clone(),
            ProviderCommand::DeleteProvider(from_value(delete_provider).unwrap()),
            ProviderStudioSaveResult::ProviderDeleted {
                provider_id: provider_id.clone(),
            },
        ),
    ] {
        let actual = fixture
            .http_ok(
                Method::POST,
                &format!("/api/v1/provider-studio/{route}"),
                Some(body),
            )
            .await;
        let expected = operations
            .http_management_command(ManagementCommand::Providers(command))
            .await;
        assert_eq!(actual, json!(result), "{route}");
        assert_eq!(actual, expected, "{route}");
        let config = fixture.saved_config();
        assert_eq!(config, operations.saved_config(), "{route}");
        let providers = &config["providers"];
        let adapters = &providers[&provider_id]["adapters"];
        let adapter = &adapters[&adapter_id];
        match route {
            "save-adapter" => {
                assert_eq!(adapter["user_agent"], "stored/1.0");
                assert!(adapter["models"].get(&model_id).is_some());
                assert_eq!(adapters["openai_chat_completions"]["user_agent"], "");
            }
            "save" => {
                assert_eq!(adapter["user_agent"], "new/2.0");
                assert_eq!(
                    adapter["models"][&model_id]["display_name"],
                    "Draft override"
                );
                assert_eq!(adapters["openai_chat_completions"]["user_agent"], "");
                assert_eq!(adapters["openai_chat_completions"]["enabled"], true);
            }
            "save-model" => assert_eq!(
                adapter["models"][&model_id]["display_name"],
                "Saved override"
            ),
            "delete-model" => assert!(adapter["models"].get(&model_id).is_none()),
            "delete-adapter" => assert!(adapters.get("openai_chat_completions").is_none()),
            "delete-provider" => assert!(providers.get(&provider_id).is_none()),
            _ => unreachable!(),
        }
    }
    operations.close().await;
    fixture.close().await;
}

#[tokio::test]
async fn retired_provider_routes_are_unmounted() {
    let Some(fixture) =
        Fixture::isolated_providers("retired_provider_routes_are_unmounted", json!({})).await
    else {
        return;
    };
    for (method, path) in [
        (Method::GET, "/api/v1/auth/providers"),
        (Method::GET, "/api/v1/auth/providers/openai"),
        (Method::DELETE, "/api/v1/auth/providers/openai"),
        (Method::PUT, "/api/v1/auth/providers/openai/api-key"),
        (Method::POST, "/api/v1/auth/providers/openai/refresh"),
        (Method::POST, "/api/v1/auth/providers/openai/browser/start"),
        (Method::POST, "/api/v1/auth/providers/openai/browser/finish"),
        (Method::POST, "/api/v1/auth/providers/openai/device/start"),
        (Method::POST, "/api/v1/auth/providers/openai/device/poll"),
        (Method::POST, "/api/v1/auth/providers/gitlab/browser/start"),
        (Method::POST, "/api/v1/auth/providers/gitlab/browser/finish"),
        (
            Method::POST,
            "/api/v1/auth/providers/github-copilot/device/start",
        ),
        (
            Method::POST,
            "/api/v1/auth/providers/github-copilot/device/poll",
        ),
        (Method::POST, "/api/v1/provider-studio/auth/start"),
        (Method::POST, "/api/v1/provider-studio/auth/continue"),
        (Method::POST, "/api/v1/providers/models"),
        (
            Method::GET,
            "/api/v1/providers/openai/configured-local-models",
        ),
    ] {
        let (status, body) = fixture.http(method.clone(), path, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}: {body}");
    }
    fixture.close().await;
}

#[tokio::test]
async fn host_workspace_writes_invalidate_http_etags_without_spurious_resolve_changes() {
    let fixture = Fixture::new().await;
    let first_path = fixture._directory.path().join("catalog-first");
    let next_path = fixture._directory.path().join("catalog-next");
    std::fs::create_dir(&first_path).unwrap();
    std::fs::create_dir(&next_path).unwrap();
    let (status, before, _) = fixture.conditional_workspaces(None).await;
    assert_eq!(status, StatusCode::OK);
    let created = fixture
        .command(json!({
            "method": "create_workspace", "params": {"path": first_path}
        }))
        .await;
    let id = created["data"]["id"].as_i64().unwrap();
    let (status, after_create, workspaces) = fixture.conditional_workspaces(Some(&before)).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "a Host create must invalidate the HTTP catalog revision"
    );
    assert_ne!(before, after_create);
    assert!(
        workspaces["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|workspace| workspace["id"] == id)
    );

    let resolved = fixture
        .command(json!({
            "method": "resolve_workspace", "params": {"path": first_path, "create_if_missing": true}
        }))
        .await;
    assert_eq!(resolved["data"]["id"], id);
    let (status, after_resolve, _) = fixture.conditional_workspaces(Some(&after_create)).await;
    assert_eq!(
        status,
        StatusCode::NOT_MODIFIED,
        "resolving an existing workspace is read-only"
    );
    assert_eq!(after_resolve, after_create);

    fixture
        .command(json!({"method": "update_workspace", "params": {
            "workspace_id": id, "path": next_path, "expected_version": created["data"]["version"]
        }}))
        .await;
    let (status, after_update, workspaces) =
        fixture.conditional_workspaces(Some(&after_create)).await;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(after_update, after_create);
    let changed = workspaces["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|workspace| workspace["id"] == id)
        .unwrap();
    assert_eq!(changed["path"], json!(next_path));
    fixture
        .command(json!({"method": "delete_workspace", "params": {"workspace_id": id}}))
        .await;
    let (status, after_delete, workspaces) =
        fixture.conditional_workspaces(Some(&after_update)).await;
    assert_eq!(status, StatusCode::OK);
    assert_ne!(after_delete, after_update);
    assert!(
        !workspaces["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|workspace| workspace["id"] == id)
    );
    fixture.close().await;
}

#[tokio::test]
async fn http_and_host_backend_share_bot_state_revisions_and_owned_conversations() {
    let fixture = Fixture::new().await;
    let create = json!({
        "request_key": "operation-parity-create", "name": "Parity Bot",
        "persona": {"instructions": "Keep source evidence."}
    });
    let created = fixture
        .command(business("create_bot", create.clone()))
        .await;
    let id = created["data"]["id"].as_str().unwrap();

    // Replaying one creation through either HTTP entry preserves its identity.
    let (status, replay) = fixture
        .http(
            Method::POST,
            "/api/v1/commands",
            Some(business("create_bot", create.clone())),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay, created);
    let (status, legacy) = fixture
        .http(Method::POST, "/api/v1/bots", Some(create))
        .await;
    assert_eq!(status, StatusCode::OK, "{legacy}");
    assert_eq!(legacy, created["data"]);

    let listed = fixture.query(business("list_bots", json!({}))).await;
    let (status, legacy) = fixture.http(Method::GET, "/api/v1/bots", None).await;
    assert_eq!(status, StatusCode::OK, "{legacy}");
    assert_eq!(legacy, listed["data"]);
    assert!(
        legacy["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|bot| bot["id"] == id)
    );

    let update = json!({
        "request_key": "operation-parity-rename",
        "expected_revision": created["data"]["revision"],
        "name": "Renamed Parity Bot", "persona": {"instructions": "Explain the evidence."}
    });
    let path = format!("/api/v1/bots/{id}");
    let (status, renamed) = fixture.http(Method::PUT, &path, Some(update)).await;
    assert_eq!(status, StatusCode::OK, "{renamed}");
    let read = fixture
        .query(business("get_bot", json!({"bot_id": id})))
        .await;
    assert_eq!(read["data"], renamed);
    assert_eq!(read["data"]["name"], "Renamed Parity Bot");

    let stale = business(
        "update_bot",
        json!({
            "bot_id": id, "request_key": "operation-parity-stale",
            "expected_revision": created["data"]["revision"],
            "name": "Stale overwrite", "persona": {"instructions": ""}
        }),
    );
    let backend = fixture
        .runtime
        .application_services()
        .session_api_backend
        .backend()
        .unwrap();
    let failure = backend
        .command(serde_json::from_value(stale.clone()).unwrap())
        .await
        .unwrap_err();
    assert_eq!(failure.category, agena_failure::FailureCategory::Conflict);
    let (status, rejected) = fixture
        .http(Method::POST, "/api/v1/commands", Some(stale))
        .await;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
    assert_eq!(
        rejected["problem"]["category"],
        serde_json::to_value(failure.category).unwrap()
    );
    assert_eq!(rejected["problem"]["code"], failure.code.as_str());

    let owner_path = format!("/api/v1/sessions?owner_bot_id={id}");
    let surface_path = "/api/v1/sessions?owner_surface=local";
    let (status, before_create, _) = fixture.conditional_get(&owner_path, None).await;
    assert_eq!(status, StatusCode::OK);
    let (status, surface_before_create, _) = fixture.conditional_get(surface_path, None).await;
    assert_eq!(status, StatusCode::OK);
    let original_local = created["data"]["local_session_id"].as_i64().unwrap();
    let reused = fixture
        .command(business(
            "create_bot_conversation",
            json!({
                "bot_id": id, "title": "A retry must not rename the local conversation"
            }),
        ))
        .await;
    assert_eq!(reused["data"]["session_id"], original_local);
    let (status, legacy_reused) = fixture
        .http(
            Method::POST,
            &format!("/api/v1/bots/{id}/sessions"),
            Some(json!({"title": "Another ignored retry title"})),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{legacy_reused}");
    assert_eq!(legacy_reused, reused["data"]);
    let (status, unchanged_owner, _) = fixture
        .conditional_get(&owner_path, Some(&before_create))
        .await;
    assert_eq!(
        status,
        StatusCode::NOT_MODIFIED,
        "reopening must not rename or duplicate the local session"
    );
    assert_eq!(unchanged_owner, before_create);
    fixture
        .command(json!({"method":"delete_session","params":{"session_id":original_local}}))
        .await;
    let without_local = fixture
        .query(business("get_bot", json!({"bot_id": id})))
        .await;
    assert!(without_local["data"]["local_session_id"].is_null());
    let (status, conversation) = fixture
        .http(
            Method::POST,
            "/api/v1/commands",
            Some(business(
                "create_bot_conversation",
                json!({"bot_id": id, "title": "HTTP conversation"}),
            )),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{conversation}");
    assert_eq!(conversation["data"]["bot_id"], id);
    let session_id = conversation["data"]["session_id"].as_i64().unwrap();
    assert_ne!(
        session_id, original_local,
        "deletion must create a fresh local conversation"
    );
    let owned = fixture
        .query(json!({
            "method": "list_sessions", "params": {"owner_bot_id": id}
        }))
        .await;
    assert!(
        owned["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|session| session["id"] == session_id),
        "the Bot's global conversation must survive its explicit owner filter: {owned}"
    );
    assert!(
        owned["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|session| session["owner_bot_id"] == id)
    );
    let (status, after_create, legacy_owned) = fixture
        .conditional_get(&owner_path, Some(&before_create))
        .await;
    assert_eq!(status, StatusCode::OK, "{legacy_owned}");
    assert_ne!(before_create, after_create);
    assert_eq!(legacy_owned, owned["data"]);
    let (status, unchanged, _) = fixture
        .conditional_get(&owner_path, Some(&after_create))
        .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    assert_eq!(unchanged, after_create);
    let by_surface = fixture
        .query(json!({
            "method": "list_sessions", "params": {"owner_surface": "local"}
        }))
        .await;
    assert!(
        by_surface["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|session| session["id"] == session_id)
    );
    let (status, surface_after_create, legacy_surface) = fixture
        .conditional_get(surface_path, Some(&surface_before_create))
        .await;
    assert_eq!(status, StatusCode::OK, "{legacy_surface}");
    assert_ne!(surface_before_create, surface_after_create);
    assert_eq!(legacy_surface, by_surface["data"]);
    let (status, _, _) = fixture
        .conditional_get(surface_path, Some(&surface_after_create))
        .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);

    fixture
        .command(extended_session(
            "update_metadata",
            json!({
                "session_id": session_id, "title": "Changed through the backend"
            }),
        ))
        .await;
    let (status, after_update, updated) = fixture
        .conditional_get(&owner_path, Some(&after_create))
        .await;
    assert_eq!(status, StatusCode::OK, "{updated}");
    assert_ne!(after_update, after_create);
    let changed = updated["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|session| session["id"] == session_id)
        .unwrap();
    assert_eq!(changed["title"], "Changed through the backend");

    let parent_path = format!("/api/v1/sessions?parent_id={session_id}");
    let (status, before_child, _) = fixture.conditional_get(&parent_path, None).await;
    assert_eq!(status, StatusCode::OK);
    // Seed a global child through the same durable kernel without starting a run.
    let kernel = fixture.application.session_kernel().unwrap();
    let parent: agena_storage::kernel::SessionId = session_id.try_into().unwrap();
    let owner = kernel
        .reader
        .configuration(parent)
        .await
        .unwrap()
        .owner
        .clone();
    let child = kernel
        .sessions
        .create_global(
            agena_storage::kernel::RequestId::new(),
            "Global child".into(),
            agena_storage::kernel::SessionConfiguration {
                owner,
                parent_session_id: Some(parent),
                relation_kind: agena_domain::SessionRelationKind::Child,
                ..Default::default()
            },
        )
        .await
        .unwrap()
        .value
        .id
        .get();
    let (status, after_child, children) = fixture
        .conditional_get(&parent_path, Some(&before_child))
        .await;
    assert_eq!(status, StatusCode::OK, "{children}");
    assert_ne!(before_child, after_child);
    assert!(
        children["items"]
            .as_array()
            .unwrap()
            .iter()
            .any(|session| session["id"] == child)
    );
    let (status, _, _) = fixture
        .conditional_get(&parent_path, Some(&after_child))
        .await;
    assert_eq!(status, StatusCode::NOT_MODIFIED);
    let ensured = fixture
        .command(business("ensure_bot_session", json!({"bot_id": id})))
        .await;
    let (status, legacy_ensured) = fixture
        .http(Method::POST, &format!("/api/v1/bots/{id}/session"), None)
        .await;
    assert_eq!(status, StatusCode::OK, "{legacy_ensured}");
    assert_eq!(legacy_ensured, ensured["data"]);

    fixture.close().await;
}

#[tokio::test]
async fn http_and_host_backend_share_notification_filters_actions_and_dismissals() {
    let fixture = Fixture::new().await;
    fixture.application.notifications().ingest(Notification {
        id: "operation-parity-notification".into(),
        kind: NotificationKind::Notice {
            code: "operation-parity".into(),
        },
        severity: NotificationSeverity::Info,
        scope: NotificationScope::Plugin("operation-parity".into()),
        surface: NotificationSurface::Log,
        source: NotificationSource::Plugin,
        summary: "A shared notification".into(),
        detail: None,
        control: Default::default(),
        actions: vec![NotificationAction {
            id: "copy".into(),
            label: "Copy".into(),
            target: ActionTarget::Copy {
                text: "shared result".into(),
            },
        }],
        priority: 0,
        dedup_key: None,
        created_at_ms: 100,
        expires_at_ms: None,
        dismissed: false,
    });
    let filter = json!({"scope_kind": "plugin", "scope_key": "operation-parity"});
    let listed = fixture
        .query(business("list_notifications", filter.clone()))
        .await;
    assert_eq!(listed["data"]["items"].as_array().unwrap().len(), 1);
    let legacy_path = "/api/v1/notifications?scope_kind=plugin&scope_key=operation-parity";
    let (status, legacy) = fixture.http(Method::GET, legacy_path, None).await;
    assert_eq!(status, StatusCode::OK, "{legacy}");
    assert_eq!(legacy, listed["data"]);

    let resolved = fixture
        .command(business(
            "resolve_notification_action",
            json!({
                "notification_id": "operation-parity-notification", "action_id": "copy"
            }),
        ))
        .await;
    let (status, legacy_target) = fixture
        .http(
            Method::POST,
            "/api/v1/notifications/operation-parity-notification/actions/copy",
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{legacy_target}");
    assert_eq!(legacy_target, resolved["data"]);
    assert_eq!(
        legacy_target,
        json!({"target": "copy", "text": "shared result"})
    );

    let (status, dismissed) = fixture
        .http(
            Method::POST,
            "/api/v1/commands",
            Some(business(
                "dismiss_notification",
                json!({"notification_id": "operation-parity-notification"}),
            )),
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{dismissed}");
    let active = fixture.query(business("list_notifications", filter)).await;
    assert_eq!(active["data"]["items"], json!([]));
    let all = fixture
        .query(business(
            "list_notifications",
            json!({
                "scope_kind": "plugin", "scope_key": "operation-parity", "active_only": false
            }),
        ))
        .await;
    assert_eq!(all["data"]["items"][0]["dismissed"], true);
    let (status, legacy_all) = fixture
        .http(
            Method::GET,
            &format!("{legacy_path}&active_only=false"),
            None,
        )
        .await;
    assert_eq!(status, StatusCode::OK, "{legacy_all}");
    assert_eq!(legacy_all, all["data"]);

    let invalid = business("list_notifications", json!({"scope_kind": "session"}));
    let backend = fixture
        .runtime
        .application_services()
        .session_api_backend
        .backend()
        .unwrap();
    let failure = backend
        .query(serde_json::from_value(invalid.clone()).unwrap())
        .await
        .unwrap_err();
    assert_eq!(
        failure.category,
        agena_failure::FailureCategory::InvalidInput
    );
    let (status, rejected) = fixture
        .http(Method::POST, "/api/v1/queries", Some(invalid))
        .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{rejected}");
    assert_eq!(rejected["problem"]["code"], failure.code.as_str());

    fixture.close().await;
}

#[test]
fn chunked_attachment_retries_publish_one_file_across_transports() {
    // Managed attachment paths have process scope. Give the child its own data
    // root without mutating this process's environment or other test fixtures.
    const CHILD: &str = "AGENA_OPERATION_PARITY_CHILD";
    if std::env::var_os(CHILD).is_none() {
        let directory = tempfile::tempdir().unwrap();
        let result = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "chunked_attachment_retries_publish_one_file_across_transports",
                "--nocapture",
            ])
            .env(CHILD, "1")
            .env("AGENA_DATA_DIR", directory.path().join("managed"))
            .output()
            .unwrap();
        assert!(
            result.status.success(),
            "isolated attachment test failed: {}\n{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        return;
    }
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(async {
            let fixture = Fixture::new().await;
            let created = fixture
                .command(business(
                    "create_bot",
                    json!({
                        "request_key": "attachment-parity-bot", "name": "Attachment Bot"
                    }),
                ))
                .await;
            let session = fixture
                .command(business(
                    "ensure_bot_session",
                    json!({
                        "bot_id": created["data"]["id"]
                    }),
                ))
                .await;
            let session_id = session["data"]["session_id"].as_i64().unwrap();
            let upload = fixture
                .command(extended_session(
                    "begin_upload",
                    json!({
                        "kind": "attachment", "session_id": session_id,
                        "filename": "evidence.txt", "mime": "text/plain"
                    }),
                ))
                .await;
            let transfer_id = upload["data"]["transfer_id"].clone();
            let first = extended_session(
                "write_transfer",
                json!({
                    "transfer_id": transfer_id, "offset": 0, "data_base64": "YWJj"
                }),
            );
            let (status, written) = fixture
                .http(Method::POST, "/api/v1/commands", Some(first.clone()))
                .await;
            assert_eq!(status, StatusCode::OK, "{written}");
            assert_eq!(written["data"]["next_offset"], 3);
            assert_eq!(fixture.command(first).await, written);
            let appended = fixture
                .command(extended_session(
                    "write_transfer",
                    json!({
                        "transfer_id": transfer_id, "offset": 3, "data_base64": "ZGVm"
                    }),
                ))
                .await;
            assert_eq!(appended["data"]["next_offset"], 6);
            let finish = extended_session("finish_upload", json!({"transfer_id": transfer_id}));
            let completed = fixture.command(finish.clone()).await;
            let (status, replay) = fixture
                .http(Method::POST, "/api/v1/commands", Some(finish))
                .await;
            assert_eq!(status, StatusCode::OK, "{replay}");
            assert_eq!(
                replay, completed,
                "retrying completion must return the original committed file"
            );
            assert_eq!(completed["data"]["size_bytes"], 6);
            let path = std::path::Path::new(completed["data"]["path"].as_str().unwrap());
            let data_root = std::path::PathBuf::from(std::env::var_os("AGENA_DATA_DIR").unwrap());
            assert!(path.starts_with(data_root));
            assert_eq!(std::fs::read(path).unwrap(), b"abcdef");
            assert_eq!(
                std::fs::read_dir(path.parent().unwrap()).unwrap().count(),
                1
            );

            let media = fixture
                .command(extended_session(
                    "open_media",
                    json!({
                        "session_id": session_id, "path": path
                    }),
                ))
                .await;
            let download_id = media["data"]["transfer_id"].clone();
            let chunk = fixture
                .query(extended_session(
                    "read_transfer",
                    json!({
                        "transfer_id": download_id, "offset": 0
                    }),
                ))
                .await;
            assert_eq!(chunk["data"]["data_base64"], "YWJjZGVm");
            assert_eq!(chunk["data"]["eof"], true);
            for id in [transfer_id, download_id] {
                fixture
                    .command(extended_session(
                        "close_transfer",
                        json!({"transfer_id": id}),
                    ))
                    .await;
            }
            fixture.close().await;
        });
}
