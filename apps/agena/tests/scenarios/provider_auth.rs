//! Provider Auth and Studio acceptance against the server, Vault and model transports.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use agena_api::{
    management::provider::{
        AuthFlowKind, CredentialId, CredentialLifecycleState, ProviderAuthCredentialResource,
        ProviderAuthCredentialsResponse, ProviderAuthFlowResponse, ProviderAuthMethodsResponse,
        ProviderAvailabilityStatus, ProviderConfigDraft, ProviderStudioSaveResult,
        PublicAuthFlowStep,
    },
    resource::{
        ModelRef, PluginLogListResponse, ProviderAdapterModelsResponse, ProviderSummaryResource,
        RunOptions,
    },
};
use agena_plugin_sdk::{
    PluginManifest, SettingsNodeKind, provider_auth_export, rpc::PROTOCOL_VERSION,
};
use agena_runtime::provider::auth::CredentialVault;
use agena_testkit::{
    ModelOptions, ModelProtocol, ModelRequest, ModelRoute, Reply, RequestMatch, SettingsLayer,
    TestAgenaBuilder, TestCase, TestHttpClient, TestResult,
};
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    routing::get,
};
use jsonwebtoken::{Algorithm, DecodingKey, crypto::verify};
use reqwest::Method;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use url::Url;

use super::fixture;

const STUDIO_DRAFT: &str = "/api/v1/provider-studio/draft";
const STUDIO_SAVE: &str = "/api/v1/provider-studio/save";
const ADAPTER: &str = "openai_responses";
const API_KEY_METHOD: &str = "core.api_key";
const PLUGIN: &str = "fixture.provider-auth";
const PLUGIN_METHOD: &str = "fixture.provider-auth.login";
const SPOOFER: &str = "fixture.auth-spoofer";
const SPOOFED_METHOD: &str = "fixture.provider-auth.spoofed";
const PLUGIN_PROVIDER: &str = "stdio-vault";
const PLUGIN_MODEL: &str = "stdio-discovered-model";
const PLUGIN_BASE_PATH: &str = "/plugin/v1";
const PLUGIN_REQUEST_PATH: &str = "/plugin/v1/responses";
const INITIAL_TOKEN: &str = "stdio-vault-fixture-token-d4457a9a20";
const ROTATED_TOKEN: &str = "stdio-vault-fixture-token-d4457a9a20-rotated";
const ACCOUNT: &str = "fixture-team";
const DIALECT_HEADER: &str = "stdio-auth-dialect";
const SIGNED_PROMPT: &str = "Private signing prompt 7b68f19e";
const REFRESH_PROMPT: &str = "Private refresh prompt 2e61d4ac";

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn builtin_api_key_stages_promotes_survives_provider_rename_and_deletes() -> TestResult {
    const KEY: &str = "vault-only-fixture-api-key";
    const INITIAL: &str = "builtin-vault";
    const RENAMED: &str = "renamed-vault";
    fixture()
        .run(|case| async move {
            let http = case.http().await;
            let methods = auth_methods(&http).await?;
            let api_key = methods
                .methods
                .iter()
                .find(|m| m.id.as_ref() == API_KEY_METHOD)
                .context("core.api_key must be discoverable")?;
            assert!(api_key.owner_plugin.is_none());
            assert!(
                api_key
                    .login_flows
                    .iter()
                    .any(|flow| flow.id == "api_key" && flow.kind == AuthFlowKind::Form)
            );
            assert!(
                methods
                    .methods
                    .iter()
                    .any(|m| m.id.as_ref() == "builtin.gitlab_duo")
            );

            let started = start_form(&http, API_KEY_METHOD, "api_key", json!({})).await?;
            assert_prompt_form(&started, "api_key")?;
            let completed = continue_form(&http, &started.flow_id, json!({"api_key": KEY})).await?;
            let staged = staged_credential(completed, &started.flow_id, API_KEY_METHOD, None)?;
            let id = &staged.credential_id;
            assert_eq!(get_credential(&http, id).await?, staged);
            assert!(
                saved_config(&case, &[KEY]).await?["providers"]
                    .get(INITIAL)
                    .is_none()
            );

            let model = case.model();
            let mut draft = provider_draft(&http, INITIAL, model.base_url(), &staged).await?;
            configure_responses_model(&mut draft, model.model_id())?;
            assert_eq!(save_provider(&http, &draft).await?.as_ref(), Some(id));
            let active = get_credential(&http, id).await?;
            assert_eq!(active.state, CredentialLifecycleState::Active);
            assert_eq!(active.bound_providers, [INITIAL]);
            let config = saved_config(&case, &[KEY]).await?;
            assert_eq!(
                config["providers"][INITIAL]["auth"]["method"],
                API_KEY_METHOD
            );
            assert_eq!(
                config["providers"][INITIAL]["auth"]["credential_id"],
                json!(id)
            );

            for prompt in ["use saved key", "use key after rename"] {
                model
                    .expect(
                        RequestMatch::user_text(prompt)
                            .model(model.model_id())
                            .header("authorization", format!("Bearer {KEY}")),
                    )
                    .reply(Reply::text("Vault authenticated"));
            }
            complete(
                &case,
                INITIAL,
                model.model_id(),
                "use saved key",
                "Vault authenticated",
            )
            .await?;

            let mut renamed: ProviderConfigDraft = http
                .get(&format!("{STUDIO_DRAFT}?provider_id={INITIAL}"))
                .await?
                .require_success()?
                .json()?;
            assert_eq!(renamed.source_provider_id.as_deref(), Some(INITIAL));
            assert_eq!(renamed.auth.credential_id.as_ref(), Some(id));
            renamed.provider_id = RENAMED.into();
            let _ = save_provider(&http, &renamed).await?;
            let credential = get_credential(&http, id).await?;
            assert_eq!(credential.state, CredentialLifecycleState::Active);
            assert_eq!(credential.bound_providers, [RENAMED]);
            let config = saved_config(&case, &[KEY]).await?;
            assert!(config["providers"].get(INITIAL).is_none());
            assert_eq!(
                config["providers"][RENAMED]["auth"]["credential_id"],
                json!(id)
            );
            complete(
                &case,
                RENAMED,
                model.model_id(),
                "use key after rename",
                "Vault authenticated",
            )
            .await?;

            let deleted = http.delete_provider_auth_credential(id.as_ref()).await?;
            assert_eq!(deleted.status, StatusCode::NO_CONTENT);
            assert!(deleted.body.is_empty());
            let missing = http.get_provider_auth_credential(id.as_ref()).await?;
            assert_eq!(missing.status, StatusCode::NOT_FOUND);
            assert_eq!(
                missing.json::<Value>()?["problem"]["code"],
                "resource.not_found"
            );
            let listed: ProviderAuthCredentialsResponse = http
                .list_provider_auth_credentials()
                .await?
                .require_success()?
                .json()?;
            assert!(listed.credentials.is_empty());
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_studio_saves_custom_api_with_zero_models_and_manual_model_after_failed_discovery()
-> TestResult {
    const KEY: &str = "custom-api-zero-models-key";
    const PROVIDER: &str = "custom-relay";
    const CHAT_ADAPTER: &str = "openai_chat_completions";
    const MANUAL_MODEL: &str = "manual-relay-model";
    fixture()
        .run(|case| async move {
            let http = case.http().await;

            // Single-step inline API key staging used by the rewritten Provider Studio.
            let completed: ProviderAuthFlowResponse = http
                .start_provider_auth_flow(&json!({
                    "method_id": API_KEY_METHOD,
                    "flow_id": "api_key",
                    "config": {},
                    "form_values": {"api_key": KEY},
                    "staged": true,
                }))
                .await?
                .require_success()?
                .json()?;
            let flow_id = completed.flow_id.clone();
            let staged = staged_credential(completed, &flow_id, API_KEY_METHOD, None)?;
            let id = &staged.credential_id;

            // Save the custom API provider with zero models listed.
            let draft = provider_draft(&http, PROVIDER, case.model().base_url(), &staged).await?;
            let saved: ProviderStudioSaveResult = http
                .send_json(
                    Method::POST,
                    STUDIO_SAVE,
                    &json!({
                        "draft": draft,
                        "adapter_models": [],
                        "selected_adapter_ids": [CHAT_ADAPTER],
                        "selected_model_keys": [],
                        "model_config_values": {},
                    }),
                )
                .await?
                .require_success()?
                .json()?;
            assert!(matches!(
                saved,
                ProviderStudioSaveResult::ProviderDraftSaved {
                    ref provider_id,
                    ref promoted_credential_id,
                } if provider_id == PROVIDER && promoted_credential_id.as_ref() == Some(id)
            ));

            let config = saved_config(&case, &[KEY]).await?;
            assert_eq!(config["providers"][PROVIDER]["auth"]["credential_id"], json!(id));
            assert_eq!(
                config["providers"][PROVIDER]["adapters"][CHAT_ADAPTER]["enabled"],
                json!(true)
            );
            assert!(
                config["providers"][PROVIDER]["adapters"][CHAT_ADAPTER]["models"]
                    .as_object()
                    .is_none_or(|models| models.is_empty())
            );

            // Re-saving with a failed live discovery listing AND a manually selected model
            // must persist the manually added model instead of dropping the adapter's models.
            let reloaded: ProviderConfigDraft = http
                .get(&format!("{STUDIO_DRAFT}?provider_id={PROVIDER}"))
                .await?
                .require_success()?
                .json()?;
            let manual_key = format!("{CHAT_ADAPTER}\u{1f}{MANUAL_MODEL}");
            let saved_manual: ProviderStudioSaveResult = http
                .send_json(
                    Method::POST,
                    STUDIO_SAVE,
                    &json!({
                        "draft": reloaded,
                        "adapter_models": [{
                            "adapter_id": CHAT_ADAPTER,
                            "enabled": true,
                            "models": [{
                                "id": MANUAL_MODEL,
                                "provider_id": PROVIDER,
                                "adapter_id": CHAT_ADAPTER,
                                "capabilities": {},
                                "metadata": {},
                                "thinking_modes": [],
                                "speed_modes": {},
                                "native_compaction": true,
                            }],
                            "failure": {
                                "id": "00000000-0000-0000-0000-000000000001",
                                "code": "provider.unavailable",
                                "category": "dependency_unavailable",
                                "responsibility": "dependency",
                                "retry": "backoff",
                                "recovery": "retry",
                                "impact": "request_rejected",
                                "user": { "key": "provider-unavailable", "fallback": "404 Not Found" },
                            },
                        }],
                        "selected_adapter_ids": [CHAT_ADAPTER],
                        "selected_model_keys": [manual_key],
                        "model_config_values": {},
                    }),
                )
                .await?
                .require_success()?
                .json()?;
            assert!(matches!(
                saved_manual,
                ProviderStudioSaveResult::ProviderDraftSaved { ref provider_id, .. }
                if provider_id == PROVIDER
            ));

            let config = saved_config(&case, &[KEY]).await?;
            assert!(
                config["providers"][PROVIDER]["adapters"][CHAT_ADAPTER]["models"]
                    .get(MANUAL_MODEL)
                    .is_some(),
                "manual model should be persisted even when adapter discovery reported a failure: {config}"
            );
            Ok(())
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn provider_studio_discovers_multi_protocol_bearer_gateway_models_and_preserves_saved_settings()
-> TestResult {
    const GATEWAY_KEY: &str = "gw-bearer-secret-key-91a3";
    const INLINE_KEY: &str = "inline-headless-secret-key-42c9";
    const REPLACEMENT_KEY: &str = "vault-replacement-key-88f1";
    const GATEWAY_PROVIDER: &str = "shared-gateway";
    const HEADLESS_PROVIDER: &str = "headless-gateway";
    const TENANT_HEADER: &str = "x-gateway-tenant";
    const TENANT_VALUE: &str = "acme-research";

    let anthropic_x_api_key_rejections = Arc::new(AtomicUsize::new(0));
    let gemini_goog_key_rejections = Arc::new(AtomicUsize::new(0));

    fixture()
        .configure_global_with(|config, _, _| {
            config["providers"][HEADLESS_PROVIDER] = json!({
                "enabled": false,
                "endpoint": {"base_url": "http://127.0.0.1:9"},
                "auth": {"method": API_KEY_METHOD},
                "adapters": {
                    "anthropic": {"enabled": false, "models": {}}
                }
            });
        })
        .cli_override(format!(
            "providers.{HEADLESS_PROVIDER}.auth.config.inline_api_key={INLINE_KEY}"
        ))
        .run(|case| {
            let anthropic_rejections = anthropic_x_api_key_rejections.clone();
            let gemini_rejections = gemini_goog_key_rejections.clone();
            async move {
                let gateway = case
                    .serve_http(
                        Router::new()
                            .route(
                                "/v1/models",
                                get({
                                    let anthropic_rejections = anthropic_rejections.clone();
                                    move |headers: HeaderMap| {
                                        let anthropic_rejections = anthropic_rejections.clone();
                                        async move {
                                            let auth = headers
                                                .get("authorization")
                                                .and_then(|value| value.to_str().ok());
                                            if auth != Some(&format!("Bearer {GATEWAY_KEY}")) {
                                                if headers.contains_key("x-api-key") {
                                                    anthropic_rejections
                                                        .fetch_add(1, Ordering::SeqCst);
                                                }
                                                return (
                                                    StatusCode::UNAUTHORIZED,
                                                    Json(json!({
                                                        "error": {"message": "Bearer token required"}
                                                    })),
                                                );
                                            }
                                            (
                                                StatusCode::OK,
                                                Json(json!({
                                                    "object": "list",
                                                    "data": [
                                                        {"id": "gpt-4.1-mini"},
                                                        {"id": "claude-sonnet-4-5", "display_name": "Claude Sonnet 4.5"}
                                                    ]
                                                })),
                                            )
                                        }
                                    }
                                }),
                            )
                            .route(
                                "/v1beta/models",
                                get({
                                    let gemini_rejections = gemini_rejections.clone();
                                    move |headers: HeaderMap| {
                                        let gemini_rejections = gemini_rejections.clone();
                                        async move {
                                            let auth = headers
                                                .get("authorization")
                                                .and_then(|value| value.to_str().ok());
                                            if auth != Some(&format!("Bearer {GATEWAY_KEY}")) {
                                                if headers.contains_key("x-goog-api-key") {
                                                    gemini_rejections
                                                        .fetch_add(1, Ordering::SeqCst);
                                                }
                                                return (
                                                    StatusCode::UNAUTHORIZED,
                                                    Json(json!({
                                                        "error": {"message": "Bearer token required"}
                                                    })),
                                                );
                                            }
                                            (
                                                StatusCode::OK,
                                                Json(json!({
                                                    "object": "list",
                                                    "data": [
                                                        {"id": "gemini-2.5-pro", "display_name": "Gemini 2.5 Pro"}
                                                    ]
                                                })),
                                            )
                                        }
                                    }
                                }),
                            )
                            .route(
                                "/tenant/v1/models",
                                get(|headers: HeaderMap| async move {
                                    let tenant = headers
                                        .get(TENANT_HEADER)
                                        .and_then(|value| value.to_str().ok());
                                    let auth = headers
                                        .get("authorization")
                                        .and_then(|value| value.to_str().ok());
                                    let valid_auth = matches!(
                                        auth,
                                        Some(header)
                                            if header == format!("Bearer {INLINE_KEY}")
                                                || header == format!("Bearer {REPLACEMENT_KEY}")
                                    );
                                    if tenant != Some(TENANT_VALUE) || !valid_auth {
                                        return (
                                            StatusCode::UNAUTHORIZED,
                                            Json(json!({"error": {"message": "unauthorized"}})),
                                        );
                                    }
                                    (
                                        StatusCode::OK,
                                        Json(json!({
                                            "object": "list",
                                            "data": [{"id": "tenant-claude-model"}]
                                        })),
                                    )
                                }),
                            ),
                    )
                    .await?;

                let http = case.http().await;
                // User pasted "Bearer <key>" with surrounding whitespace; core.api_key normalizes it.
                let completed: ProviderAuthFlowResponse = http
                    .start_provider_auth_flow(&json!({
                        "method_id": API_KEY_METHOD,
                        "flow_id": "api_key",
                        "config": {},
                        "form_values": {"api_key": format!("  Bearer {GATEWAY_KEY}  ")},
                        "staged": true,
                    }))
                    .await?
                    .require_success()?
                    .json()?;
                let flow_id = completed.flow_id.clone();
                let staged = staged_credential(completed, &flow_id, API_KEY_METHOD, None)?;

                // Versioned `/v1` endpoint shared across OpenAI, Anthropic, and Gemini adapters.
                let draft =
                    provider_draft(&http, GATEWAY_PROVIDER, &gateway.url("/v1"), &staged).await?;
                let listing: ProviderAdapterModelsResponse = http
                    .send_json(
                        Method::POST,
                        &format!("{STUDIO_DRAFT}/models"),
                        &json!({
                            "draft": draft,
                            "adapter_ids": ["openai_chat_completions", "anthropic", "gemini"],
                        }),
                    )
                    .await?
                    .require_success()?
                    .json()?;
                for expected_adapter in ["openai_chat_completions", "anthropic", "gemini"] {
                    let entry = listing
                        .adapters
                        .iter()
                        .find(|entry| entry.adapter_id == expected_adapter)
                        .with_context(|| format!("missing {expected_adapter} listing"))?;
                    assert!(
                        entry.failure.is_none(),
                        "{expected_adapter} failed discovery: {:?}",
                        entry.failure
                    );
                    assert!(
                        !entry.models.is_empty(),
                        "{expected_adapter} returned no models"
                    );
                }
                let gemini_entry = listing
                    .adapters
                    .iter()
                    .find(|entry| entry.adapter_id == "gemini")
                    .context("gemini entry")?;
                assert_eq!(
                    gemini_entry.resolved_base_url.as_deref(),
                    Some(gateway.url("/v1beta").as_str())
                );
                assert!(
                    gemini_entry
                        .models
                        .iter()
                        .any(|model| model.id == "gemini-2.5-pro")
                );
                assert_eq!(anthropic_rejections.load(Ordering::SeqCst), 1);
                assert_eq!(gemini_rejections.load(Ordering::SeqCst), 1);

                // Seed a saved headless provider whose `inline_api_key` comes from `--set` CLI override
                // and whose adapter carries non-default `auth_header`/`auth_scheme`/`extra_headers`.
                let mut raw_config: Value = serde_json::from_str(
                    &tokio::fs::read_to_string(&case.paths().global_config).await?,
                )?;
                raw_config["providers"][HEADLESS_PROVIDER] = json!({
                    "enabled": true,
                    "endpoint": {"base_url": gateway.url("/tenant")},
                    "auth": {
                        "method": API_KEY_METHOD,
                    },
                    "adapters": {
                        "anthropic": {
                            "enabled": true,
                            "auth_header": "Authorization",
                            "auth_scheme": "Bearer",
                            "extra_headers": {(TENANT_HEADER): TENANT_VALUE},
                            "models": {},
                        }
                    }
                });
                case.write_config(SettingsLayer::Global, raw_config).await?;
                case.restart().await?;
                let http = case.http().await;

                let mut loaded: ProviderConfigDraft = http
                    .get(&format!("{STUDIO_DRAFT}?provider_id={HEADLESS_PROVIDER}"))
                    .await?
                    .require_success()?
                    .json()?;
                assert_eq!(
                    loaded.auth.config.get("inline_api_key"),
                    Some(&json!("[REDACTED]"))
                );

                // Listing models on the unmodified redacted draft restores `inline_api_key`
                // and inherits saved `auth_header`/`auth_scheme`/`extra_headers`.
                let redacted_listing: ProviderAdapterModelsResponse = http
                    .send_json(
                        Method::POST,
                        &format!("{STUDIO_DRAFT}/models"),
                        &json!({"draft": loaded, "adapter_ids": ["anthropic"]}),
                    )
                    .await?
                    .require_success()?
                    .json()?;
                assert!(
                    redacted_listing.adapters[0].failure.is_none(),
                    "redacted draft discovery failed: {:?}",
                    redacted_listing.adapters[0].failure
                );
                assert_eq!(
                    redacted_listing.adapters[0].models[0].id,
                    "tenant-claude-model"
                );

                // Saving the unmodified redacted draft strips literal `"[REDACTED]"` from `agena.json`
                // while keeping the CLI `--set ...inline_api_key=...` override active in runtime.
                let _ = save_provider(&http, &loaded).await?;
                let disk_after_redacted_save =
                    saved_config(&case, &[INLINE_KEY, "[REDACTED]"]).await?;
                assert!(
                    disk_after_redacted_save["providers"][HEADLESS_PROVIDER]["auth"]["config"]
                        .get("inline_api_key")
                        .is_none()
                );

                // Replacing the key with a newly staged Vault credential still inherits saved
                // adapter headers/options during draft discovery, and strips `inline_api_key` on save.
                let replacement_flow: ProviderAuthFlowResponse = http
                    .start_provider_auth_flow(&json!({
                        "method_id": API_KEY_METHOD,
                        "flow_id": "api_key",
                        "config": {},
                        "form_values": {"api_key": REPLACEMENT_KEY},
                        "staged": true,
                    }))
                    .await?
                    .require_success()?
                    .json()?;
                let replacement_flow_id = replacement_flow.flow_id.clone();
                let replacement =
                    staged_credential(replacement_flow, &replacement_flow_id, API_KEY_METHOD, None)?;
                loaded.auth.credential_id = Some(replacement.credential_id.clone());
                loaded.auth.config.remove("inline_api_key");
                let replaced_listing: ProviderAdapterModelsResponse = http
                    .send_json(
                        Method::POST,
                        &format!("{STUDIO_DRAFT}/models"),
                        &json!({"draft": loaded, "adapter_ids": ["anthropic"]}),
                    )
                    .await?
                    .require_success()?
                    .json()?;
                assert!(
                    replaced_listing.adapters[0].failure.is_none(),
                    "replacement key discovery failed: {:?}",
                    replaced_listing.adapters[0].failure
                );
                assert_eq!(
                    save_provider(&http, &loaded).await?.as_ref(),
                    Some(&replacement.credential_id)
                );
                let final_config = saved_config(&case, &[INLINE_KEY, REPLACEMENT_KEY]).await?;
                assert_eq!(
                    final_config["providers"][HEADLESS_PROVIDER]["auth"]["credential_id"],
                    json!(replacement.credential_id)
                );
                assert!(
                    final_config["providers"][HEADLESS_PROVIDER]["auth"]["config"]
                        .get("inline_api_key")
                        .is_none()
                );
                Ok(())
            }
        })
        .await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdio_auth_discovers_signs_and_rotates_the_vault_before_replay() -> TestResult {
    stdio_fixture()
        .expect_plugin(SPOOFER)
        .configure_global_with(|config, paths, _| {
            config["plugins"]["list"][SPOOFER] =
                plugin_config("auth-spoofer", SPOOFED_METHOD, &paths.workspace);
        })
        .run(exercise_stdio_provider_auth)
        .await
}

async fn exercise_stdio_provider_auth(case: TestCase) -> TestResult {
    let http = case.http().await;
    let methods = auth_methods(&http).await?;
    let method = methods
        .methods
        .iter()
        .find(|m| m.id.as_ref() == PLUGIN_METHOD)
        .context("stdio provider-auth method must be discoverable")?;
    assert_eq!(method.owner_plugin.as_deref(), Some(PLUGIN));
    assert!(method.requires_credential && method.supports_refresh);
    assert!(method.supports_request_signing && method.supports_model_discovery);
    assert_eq!(method.allowed_endpoint_hosts, ["localhost"]);
    assert!(
        methods
            .methods
            .iter()
            .all(|m| m.id.as_ref() != SPOOFED_METHOD)
    );
    // The foreign descriptor came from an initialized stdio exporter.
    let spoof_calls = rpc_trace(&http, SPOOFER, "describe", 1).await?;
    assert!(
        spoof_calls
            .iter()
            .all(|rpc| rpc["method"] != "service/invoke" || rpc["params"]["method"] == "describe")
    );

    let model = case.model();
    let override_url = localhost_url(model.base_url(), PLUGIN_BASE_PATH)?;
    let staged = plugin_credential(&http, override_url.as_str()).await?;
    assert_eq!(staged.summary.account_label.as_deref(), Some(ACCOUNT));
    assert_eq!(get_credential(&http, &staged.credential_id).await?, staged);
    let configured = model.base_url().replace("/v1", "/configured/v1");
    let mut draft = provider_draft(&http, PLUGIN_PROVIDER, &configured, &staged).await?;
    draft.auth.config = plugin_auth_config(override_url.as_str());

    // Probe the staged credential through Studio before the provider exists.
    let listing: ProviderAdapterModelsResponse = http
        .send_json(
            Method::POST,
            &format!("{STUDIO_DRAFT}/models"),
            &json!({"draft": draft, "adapter_ids": [ADAPTER]}),
        )
        .await?
        .require_success()?
        .json()?;
    assert_eq!(listing.provider_id, PLUGIN_PROVIDER);
    let [adapter] = listing.adapters.as_slice() else {
        anyhow::bail!("expected one adapter: {listing:?}");
    };
    assert_eq!(adapter.adapter_id, ADAPTER);
    assert!(
        adapter.failure.is_none(),
        "model discovery failed: {:?}",
        adapter.failure
    );
    let [discovered] = adapter.models.as_slice() else {
        anyhow::bail!("expected one plugin model: {adapter:?}");
    };
    assert_eq!(discovered.id, PLUGIN_MODEL);
    assert_eq!(
        discovered.display_name.as_deref(),
        Some("Fixture Discovered Model")
    );
    assert_eq!(discovered.provider_id, PLUGIN_PROVIDER);
    assert_eq!(
        adapter.resolved_base_url.as_deref(),
        Some(override_url.as_str())
    );
    assert!(model.requests().is_empty());

    configure_responses_model(&mut draft, &discovered.id)?;
    let id = &staged.credential_id;
    assert_eq!(save_provider(&http, &draft).await?.as_ref(), Some(id));
    let active = get_credential(&http, id).await?;
    assert_eq!(active.state, CredentialLifecycleState::Active);
    assert_eq!(active.bound_providers, [PLUGIN_PROVIDER]);
    let config = saved_config(&case, &[INITIAL_TOKEN]).await?;
    assert_eq!(
        config["providers"][PLUGIN_PROVIDER]["auth"]["credential_id"],
        json!(id)
    );

    let first = model
        .expect(plugin_completion(SIGNED_PROMPT, INITIAL_TOKEN))
        .check(|request| verify_signature(request, INITIAL_TOKEN))
        .reply(Reply::text("signed completion"));
    complete(
        &case,
        PLUGIN_PROVIDER,
        PLUGIN_MODEL,
        SIGNED_PROMPT,
        "signed completion",
    )
    .await?;

    let vault = CredentialVault::at_secrets_dir(case.data_dir().join("secrets"));
    let before = vault.get(id)?.context("active Vault record")?;
    assert_eq!(
        before.payload,
        json!({"token": INITIAL_TOKEN, "account": ACCOUNT, "revision": 1})
    );
    let rejected = model
        .expect(plugin_completion(REFRESH_PROMPT, INITIAL_TOKEN))
        .after(&first)
        .check(|request| verify_signature(request, INITIAL_TOKEN))
        .reply(Reply::raw_json(
            401,
            json!({"error": {"message": "fixture token expired"}}),
        ));
    let replay_id = id.clone();
    let replay = model
        .expect(plugin_completion(REFRESH_PROMPT, ROTATED_TOKEN))
        .after(&rejected)
        .check(move |request| {
            verify_signature(request, ROTATED_TOKEN)?;
            // Read persisted state as the peer receives the replay, before it returns 200.
            let stored = vault.get(&replay_id)?.context("rotated Vault record")?;
            assert_eq!(stored.version, before.version + 1);
            assert_eq!(stored.state, CredentialLifecycleState::Active);
            assert_eq!(stored.summary.detail.as_deref(), Some("rotated"));
            assert_eq!(
                stored.payload,
                json!({"token": ROTATED_TOKEN, "account": ACCOUNT, "revision": 2})
            );
            Ok(())
        })
        .reply(Reply::text("rotated completion"));
    complete(
        &case,
        PLUGIN_PROVIDER,
        PLUGIN_MODEL,
        REFRESH_PROMPT,
        "rotated completion",
    )
    .await?;

    let observed = [
        first.observed().await?,
        rejected.observed().await?,
        replay.observed().await?,
    ];
    assert_eq!(observed[1].body_preview, observed[2].body_preview);
    assert_eq!(
        model.requests().len(),
        3,
        "the 401 must cause exactly one replay"
    );
    let trace = rpc_trace(&http, PLUGIN, "sign_request", 3).await?;
    assert_signing_trace(&trace, &observed, &override_url)?;
    let rotated = get_credential(&http, id).await?;
    assert_eq!(rotated.summary.detail.as_deref(), Some("rotated"));
    assert_eq!(rotated.bound_providers, [PLUGIN_PROVIDER]);
    let mut config = saved_config(&case, &[INITIAL_TOKEN, ROTATED_TOKEN]).await?;
    assert_eq!(
        config["providers"][PLUGIN_PROVIDER]["auth"]["credential_id"],
        json!(id)
    );

    config["plugins"]["list"][PLUGIN]["enabled"] = json!(false);
    case.write_config(SettingsLayer::Global, config).await?;
    case.restart().await?;
    let http = case.http().await;
    assert!(
        auth_methods(&http)
            .await?
            .methods
            .iter()
            .all(|m| m.id.as_ref() != PLUGIN_METHOD)
    );
    let providers: Vec<ProviderSummaryResource> = http
        .get("/api/v1/providers")
        .await?
        .require_success()?
        .json()?;
    let plugin_provider = providers
        .iter()
        .find(|p| p.provider_id == PLUGIN_PROVIDER)
        .context("disabled plugin's provider was omitted")?;
    assert_eq!(plugin_provider.auth_method.as_ref(), Some(&method.id));
    assert!(
        matches!(&plugin_provider.availability, ProviderAvailabilityStatus::Unavailable { reason } if !reason.trim().is_empty())
    );
    assert!(
        providers.iter().any(|p| p.provider_id == "testkit"
            && p.availability == ProviderAvailabilityStatus::Available)
    );
    model
        .expect(
            RequestMatch::user_text("other provider after plugin disable").model(model.model_id()),
        )
        .reply(Reply::text("other provider still serving"));
    complete(
        &case,
        "testkit",
        model.model_id(),
        "other provider after plugin disable",
        "other provider still serving",
    )
    .await?;
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stdio_auth_rejects_an_override_to_an_unauthorized_host_before_any_http() -> TestResult {
    stdio_fixture()
        .run(|case| async move {
            let requests = Arc::new(AtomicUsize::new(0));
            let peer = case
                .serve_http(Router::new().fallback({
                    let requests = requests.clone();
                    move || {
                        requests.fetch_add(1, Ordering::SeqCst);
                        async { StatusCode::UNAUTHORIZED }
                    }
                }))
                .await?;
            let forbidden_url = peer.url("/forbidden/v1");
            let http = case.http().await;
            let staged = plugin_credential(&http, &forbidden_url).await?;
            let configured = localhost_url(case.model().base_url(), "/configured/v1")?;
            let mut draft =
                provider_draft(&http, PLUGIN_PROVIDER, configured.as_str(), &staged).await?;
            draft.auth.config = plugin_auth_config(&forbidden_url);
            configure_responses_model(&mut draft, PLUGIN_MODEL)?;
            let _ = save_provider(&http, &draft).await?;

            let user = case.user().new_session().await?;
            let failed = user
                .send_with(
                    "reject unauthorized endpoint",
                    run_options(PLUGIN_PROVIDER, PLUGIN_MODEL),
                )
                .await?
                .wait_settled()
                .await?;
            failed.assert_failed()?;
            assert_eq!(
                requests.load(Ordering::SeqCst),
                0,
                "unauthorized peer received HTTP requests"
            );
            // A provider failure before assistant content is a standalone transcript part.
            let parts = user.client().session_all_parts(user.id()).await?;
            let problem = &parts
                .iter()
                .find(|part| {
                    part.kind == "error" && part.message_id == Some(failed.status.message_id)
                })
                .context("expected a structured provider error")?
                .content["problem"];
            assert_eq!(problem["code"], "configuration.invalid", "{problem}");
            assert_eq!(problem["category"], "invalid_input", "{problem}");
            assert_eq!(
                problem["user"]["fallback"], "auth endpoint override host is not allowed",
                "{problem}"
            );
            assert!(
                case.model().requests().is_empty(),
                "configured endpoint received a fallback request"
            );
            let trace = rpc_trace(&http, PLUGIN, "resolve", 1).await?;
            let resolves = service_inputs(&trace, "resolve");
            assert_eq!(resolves.len(), 1);
            assert_eq!(resolves[0]["config"]["endpoint_override"], forbidden_url);
            assert!(service_inputs(&trace, "sign_request").is_empty());
            Ok(())
        })
        .await
}

fn stdio_fixture() -> TestAgenaBuilder {
    let fixture = fixture();
    let fixture = match std::env::var("AGENA_SANDBOX").as_deref() {
        Ok("disabled") => fixture.env("AGENA_SANDBOX", "disabled"),
        _ => fixture,
    };
    fixture
        .seed_file(
            "workspace/provider-auth-plugin.py",
            include_bytes!("provider_auth/plugin.py").to_vec(),
        )
        .model_options(ModelOptions {
            routes: vec![
                ModelRoute::post(PLUGIN_REQUEST_PATH).for_protocol(ModelProtocol::OpenAiResponses),
            ],
            auto_openai_models: false,
            default_timeout: Duration::from_secs(20),
            ..Default::default()
        })
        .configure_global_with(|config, paths, _| {
            config["plugins"]["list"][PLUGIN] =
                plugin_config("provider-auth", PLUGIN_METHOD, &paths.workspace);
        })
}

fn plugin_config(name: &str, method: &str, workspace: &Path) -> Value {
    let mut manifest = PluginManifest::new("fixture", name, "1.0.0");
    manifest
        .services
        .exports
        .push(provider_auth_export(true, true, false));
    json!({"package": {"kind": "stdio", "command": "python3", "args": [
        "-I", "-B", "-u", workspace.join("provider-auth-plugin.py"),
        serde_json::to_string(&manifest).expect("fixture manifest is serializable"),
        PROTOCOL_VERSION.to_string(), method
    ]}})
}

async fn auth_methods(http: &TestHttpClient) -> Result<ProviderAuthMethodsResponse> {
    http.list_provider_auth_methods()
        .await?
        .require_success()?
        .json()
}

async fn start_form(
    http: &TestHttpClient,
    method: &str,
    flow: &str,
    config: Value,
) -> Result<ProviderAuthFlowResponse> {
    http.start_provider_auth_flow(
        &json!({"method_id": method, "flow_id": flow, "config": config, "staged": true}),
    )
    .await?
    .require_success()?
    .json()
}

async fn continue_form(
    http: &TestHttpClient,
    flow: &str,
    values: Value,
) -> Result<ProviderAuthFlowResponse> {
    let response = http
        .continue_provider_auth_flow(flow, &json!({"form_values": values}))
        .await?
        .require_success()?;
    for secret in [values["api_key"].as_str(), values["token"].as_str()]
        .into_iter()
        .flatten()
    {
        ensure!(
            !response.text()?.contains(secret),
            "auth flow echoed a plaintext credential"
        );
    }
    response.json()
}

fn assert_prompt_form(response: &ProviderAuthFlowResponse, field: &str) -> TestResult {
    let PublicAuthFlowStep::PromptForm { schema, .. } = &response.step else {
        anyhow::bail!("expected {field} form, got {:?}", response.step);
    };
    assert!(
        matches!(&schema.root.kind, SettingsNodeKind::Object { fields } if fields.len() == 1 && fields[0].id == field)
    );
    assert!(response.credential.is_none());
    Ok(())
}

fn staged_credential(
    response: ProviderAuthFlowResponse,
    flow_id: &str,
    method: &str,
    owner: Option<&str>,
) -> Result<ProviderAuthCredentialResource> {
    let PublicAuthFlowStep::Completed {
        credential_id,
        summary,
    } = response.step
    else {
        anyhow::bail!("expected completed {method} flow, got {:?}", response.step);
    };
    assert_eq!(response.flow_id, flow_id);
    assert_eq!(response.method_id.as_ref(), method);
    let credential = response
        .credential
        .context("completed flow has no credential")?;
    assert_eq!(credential.credential_id, credential_id);
    assert_eq!(credential.summary, summary);
    assert_eq!(credential.method_id, response.method_id);
    assert_eq!(credential.owner_plugin.as_deref(), owner);
    assert!(
        matches!(credential.state, CredentialLifecycleState::Staged { expires_at_ms } if expires_at_ms > credential.created_at_ms)
    );
    assert!(credential.bound_providers.is_empty());
    Ok(credential)
}

async fn plugin_credential(
    http: &TestHttpClient,
    override_url: &str,
) -> Result<ProviderAuthCredentialResource> {
    let started = start_form(
        http,
        PLUGIN_METHOD,
        "connect",
        json!(plugin_auth_config(override_url)),
    )
    .await?;
    assert_prompt_form(&started, "account")?;
    let next = continue_form(http, &started.flow_id, json!({"account": ACCOUNT})).await?;
    assert_eq!(next.flow_id, started.flow_id);
    assert_prompt_form(&next, "token")?;
    let completed = continue_form(http, &next.flow_id, json!({"token": INITIAL_TOKEN})).await?;
    staged_credential(completed, &started.flow_id, PLUGIN_METHOD, Some(PLUGIN))
}

fn plugin_auth_config(override_url: &str) -> BTreeMap<String, Value> {
    BTreeMap::from([("endpoint_override".into(), json!(override_url))])
}

async fn provider_draft(
    http: &TestHttpClient,
    provider: &str,
    endpoint: &str,
    credential: &ProviderAuthCredentialResource,
) -> Result<ProviderConfigDraft> {
    let mut draft: ProviderConfigDraft = http.get(STUDIO_DRAFT).await?.require_success()?.json()?;
    draft.provider_id = provider.into();
    draft.endpoint.base_url = Some(endpoint.into());
    draft.auth.method = credential.method_id.clone();
    draft.auth.credential_id = Some(credential.credential_id.clone());
    Ok(draft)
}

fn configure_responses_model(draft: &mut ProviderConfigDraft, model: &str) -> TestResult {
    draft.adapters.entry(ADAPTER.into()).or_default().settings = serde_json::from_value(json!({
        "enabled": true, "model_discovery": "configured_only",
        "models": {(model): {"native_compaction": false, "context_window_tokens": 131072}}
    }))?;
    Ok(())
}

async fn save_provider(
    http: &TestHttpClient,
    draft: &ProviderConfigDraft,
) -> Result<Option<CredentialId>> {
    let saved: ProviderStudioSaveResult = http
        .send_json(Method::POST, STUDIO_SAVE, &json!({"draft": draft}))
        .await?
        .require_success()?
        .json()?;
    let ProviderStudioSaveResult::ProviderDraftSaved {
        provider_id,
        promoted_credential_id,
    } = saved
    else {
        anyhow::bail!("expected a saved provider, got {saved:?}");
    };
    assert_eq!(provider_id, draft.provider_id);
    Ok(promoted_credential_id)
}

async fn get_credential(
    http: &TestHttpClient,
    id: &CredentialId,
) -> Result<ProviderAuthCredentialResource> {
    http.get_provider_auth_credential(id.as_ref())
        .await?
        .require_success()?
        .json()
}

async fn saved_config(case: &TestCase, secrets: &[&str]) -> Result<Value> {
    let document = tokio::fs::read_to_string(&case.paths().global_config).await?;
    ensure!(
        secrets.iter().all(|secret| !document.contains(secret)),
        "plaintext credential found in agena.json"
    );
    Ok(serde_json::from_str(&document)?)
}

fn run_options(provider: &str, model: &str) -> RunOptions {
    RunOptions {
        model: Some(ModelRef::new_with_adapter(provider, ADAPTER, model)),
        ..Default::default()
    }
}

async fn complete(
    case: &TestCase,
    provider: &str,
    model: &str,
    prompt: &str,
    expected: &str,
) -> TestResult {
    let user = case.user().new_session().await?;
    let result = user
        .send_with(prompt, run_options(provider, model))
        .await?
        .wait_settled()
        .await?;
    result.assert_succeeded()?;
    result.assert_assistant_text(expected)
}

fn localhost_url(base: &str, path: &str) -> Result<Url> {
    let mut url = Url::parse(base)?;
    url.set_host(Some("localhost"))?;
    url.set_path(path);
    Ok(url)
}

fn plugin_completion(prompt: &str, token: &str) -> RequestMatch {
    RequestMatch::user_text(prompt)
        .model(PLUGIN_MODEL)
        .protocol(ModelProtocol::OpenAiResponses)
        .and_named("POST to auth override", |r| {
            r.method == "POST" && r.path == PLUGIN_REQUEST_PATH
        })
        .header("x-fixture-token", token)
        .header("x-fixture-dialect", DIALECT_HEADER)
}

fn verify_signature(request: &ModelRequest, token: &str) -> TestResult {
    let signature = request
        .header("x-fixture-signature")
        .context("missing signature")?;
    let digest = request
        .header("x-fixture-body-sha256")
        .context("missing signed digest")?;
    ensure!(
        verify(
            signature,
            digest.as_bytes(),
            &DecodingKey::from_secret(token.as_bytes()),
            Algorithm::HS256
        )?,
        "invalid signed digest"
    );
    Ok(())
}

fn service_inputs<'a>(trace: &'a [Value], operation: &str) -> Vec<&'a Value> {
    trace
        .iter()
        .filter(|r| r["method"] == "service/invoke" && r["params"]["method"] == operation)
        .map(|r| &r["params"]["input"])
        .collect()
}

async fn rpc_trace(
    http: &TestHttpClient,
    plugin: &str,
    operation: &str,
    count: usize,
) -> Result<Vec<Value>> {
    let path = format!("/api/v1/plugins/{plugin}/logs");
    // Stderr is drained independently of the RPC responses.
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let response: PluginLogListResponse =
                http.get(&path).await?.require_success()?.json()?;
            let trace = response
                .logs
                .iter()
                .filter_map(|record| record.message.strip_prefix("provider-auth-fixture "))
                .map(serde_json::from_str)
                .collect::<std::result::Result<Vec<Value>, _>>()?;
            if service_inputs(&trace, operation).len() >= count {
                return Ok(trace);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .with_context(|| format!("waiting for {count} {operation} RPCs from {plugin}"))?
}

fn assert_signing_trace(
    trace: &[Value],
    requests: &[Arc<ModelRequest>],
    endpoint: &Url,
) -> TestResult {
    let logged = serde_json::to_string(trace)?;
    for prompt in [SIGNED_PROMPT, REFRESH_PROMPT] {
        ensure!(
            !logged.contains(prompt),
            "provider auth plugin received the plaintext user prompt"
        );
    }
    let resolves = service_inputs(trace, "resolve");
    let forced = resolves
        .iter()
        .filter(|input| input["force_refresh"] == true)
        .collect::<Vec<_>>();
    assert_eq!(forced.len(), 1);
    assert_eq!(forced[0]["reason"], "unauthorized401");
    assert_eq!(forced[0]["credential_payload"]["revision"], 1);

    let signs = service_inputs(trace, "sign_request");
    assert_eq!(signs.len(), requests.len());
    let url = format!("{endpoint}/responses");
    for ((input, request), revision) in signs.into_iter().zip(requests).zip([1, 1, 2]) {
        let fields: BTreeSet<_> = input
            .as_object()
            .context("expected sign_request object")?
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            fields,
            BTreeSet::from([
                "method_id",
                "config",
                "credential_payload",
                "method",
                "url",
                "headers",
                "body_sha256",
                "force_refresh"
            ])
        );
        assert_eq!(input["method_id"], PLUGIN_METHOD);
        assert_eq!(input["method"], "POST");
        assert_eq!(input["url"], url);
        assert_eq!(input["credential_payload"]["revision"], revision);
        assert_eq!(input["headers"]["x-fixture-dialect"], DIALECT_HEADER);
        assert!(
            !request.body_truncated,
            "need the complete wire body for SHA-256"
        );
        let digest = Sha256::digest(request.body_preview.as_bytes())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert_eq!(input["body_sha256"], digest);
        assert_eq!(
            request.header("x-fixture-body-sha256"),
            Some(digest.as_str())
        );
    }
    Ok(())
}
