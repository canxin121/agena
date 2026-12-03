use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Barrier, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};

use agena_domain::Model;
use agena_plugin_host::{
    PluginHost, PluginHostBuildConfig, StaticPluginRegistration,
    config::{ConfiguredPlugin, PluginsConfig},
    sdk::{
        Plugin, PluginError, PluginErrorKind, PluginManifest, PluginResult,
        PluginServiceInvokeInput, ProviderAuthPluginHandler, SettingsContract,
        dispatch_provider_auth_service, provider_auth_export,
    },
};
use agena_provider::{
    AuthDiscoverModelsRequest, AuthDiscoverModelsResponse, AuthFlowContinueRequest,
    AuthFlowDescriptor, AuthFlowKind, AuthFlowStartRequest, AuthFlowStep, AuthMethodDescriptor,
    AuthResolveReason, AuthResolveRequest, AuthResolveResponse, AuthSignRequest, AuthSignResponse,
    CredentialId, CredentialLifecycleState, CredentialSummary, ProviderConfigDraft,
    ProviderDraftUserAgentEdit, ProviderErrorKind, PublicAuthFlowStep,
};
use async_trait::async_trait;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::Notify,
    time::timeout,
};

use super::*;
use crate::{
    ManagedCredential, ProviderError, ProviderRequestHeaderHook,
    config_support::{
        ProviderAdapterDefinition, ProviderKind, draft_provider_adapter_models_target,
        managed_provider_credential,
    },
    provider::utils::{
        send_with_auth_replay, send_with_credential_refresh_protected, with_request_header_hook,
    },
};

const PLUGIN: &str = "test.auth";
const METHOD: &str = "test.auth.login";
const PRIVATE_FLOW_STATE: &str = "private-flow-state";
const INITIAL_TOKEN: &str = "private-initial-token";
const ROTATED_TOKEN: &str = "private-rotated-token";
const PRINCIPAL: &str = "fixture-principal";
const IO_TIMEOUT: Duration = Duration::from_secs(5);

struct TestRoot(PathBuf);

impl TestRoot {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "agena-runtime-provider-{}",
            CredentialId::generate()
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn vault(&self) -> Arc<CredentialVault> {
        Arc::new(CredentialVault::at_secrets_dir(self.0.join("secrets")))
    }
}

impl Drop for TestRoot {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn summary(label: &str) -> CredentialSummary {
    CredentialSummary {
        kind_label: "Fixture login".into(),
        account_label: Some(label.into()),
        account_id: None,
        enterprise_host: None,
        expires_at_ms: None,
        detail: None,
    }
}

fn active(vault: &CredentialVault) -> StoredCredential {
    vault
        .create_active(
            METHOD.parse().unwrap(),
            Some(PLUGIN.into()),
            summary("Initial"),
            PRINCIPAL.into(),
            json!({"token": INITIAL_TOKEN}),
        )
        .unwrap()
}

#[test]
fn vault_uses_injected_roots_and_projects_only_metadata() {
    let root = TestRoot::new();
    let other = TestRoot::new();
    let vault = root.vault();
    let active = active(&vault);
    assert_eq!(active.state, CredentialLifecycleState::Active);
    assert_eq!(vault.get(&active.id).unwrap(), Some(active.clone()));
    assert_eq!(root.vault().get(&active.id).unwrap(), Some(active.clone()));
    assert_eq!(other.vault().get(&active.id).unwrap(), None);
    assert_eq!(vault.list_metadata().unwrap(), [active.metadata()]);
    assert!(!format!("{active:?}").contains(INITIAL_TOKEN));
    assert!(
        serde_json::to_value(active.metadata())
            .unwrap()
            .get("payload")
            .is_none()
    );
    assert!(
        vault
            .get_for_owner(&active.id, &active.method_id, Some("test.other"))
            .is_err()
    );
    assert!(
        vault
            .get_for_owner(&active.id, &active.method_id, None)
            .is_err()
    );
    assert!(
        vault
            .get_for_owner(
                &active.id,
                &"test.auth.other".parse().unwrap(),
                Some(PLUGIN)
            )
            .is_err()
    );
    assert_eq!(
        vault
            .get_for_owner(&active.id, &active.method_id, Some(PLUGIN))
            .unwrap(),
        Some(active)
    );
}

#[test]
fn vault_promotes_once_and_sweeps_expired_staged_records() {
    let root = TestRoot::new();
    let vault = root.vault();
    let stage = |ttl| {
        vault
            .create_staged(
                METHOD.parse().unwrap(),
                Some(PLUGIN.into()),
                summary("Staged"),
                PRINCIPAL.into(),
                json!({"token": INITIAL_TOKEN}),
                ttl,
            )
            .unwrap()
    };
    let staged = stage(DEFAULT_STAGED_CREDENTIAL_TTL_MS);
    assert!(matches!(
        staged.state,
        CredentialLifecycleState::Staged { .. }
    ));
    let promoted = vault.promote_staged(&staged.id).unwrap();
    assert_eq!(promoted.state, CredentialLifecycleState::Active);
    assert_eq!(promoted.payload, staged.payload);
    assert_eq!(promoted.version, staged.version + 1);
    assert_eq!(vault.promote_staged(&staged.id).unwrap(), promoted);

    let expired = stage(0);
    assert_ne!(expired.id, staged.id);
    assert!(vault.promote_staged(&expired.id).is_err());
    let expired = stage(0);
    assert_eq!(vault.sweep_expired_staged().unwrap(), 1);
    assert!(!vault.delete(&expired.id).unwrap());
    let expired = stage(0);
    assert_eq!(vault.list_metadata().unwrap(), [promoted.metadata()]);
    assert!(!vault.delete(&expired.id).unwrap());
    assert!(vault.delete(&promoted.id).unwrap());
    assert!(vault.promote_staged(&promoted.id).is_err());
}

#[test]
fn vault_payload_cas_conflicts_across_independent_file_handles() {
    let root = TestRoot::new();
    let stored = active(&root.vault());
    let barrier = Barrier::new(2);
    let outcomes = std::thread::scope(|scope| {
        let run = |token: &'static str| {
            let vault = root.vault();
            let id = stored.id.clone();
            let version = stored.version;
            let barrier = &barrier;
            scope.spawn(move || {
                barrier.wait();
                vault
                    .cas_update_payload(
                        &id,
                        version,
                        json!({"token": token}),
                        Some(summary(token)),
                        Some(token.into()),
                    )
                    .unwrap()
            })
        };
        let left = run("left");
        let right = run("right");
        [left.join().unwrap(), right.join().unwrap()]
    });
    assert_eq!(outcomes.iter().filter(|result| result.is_some()).count(), 1);
    let committed = outcomes.into_iter().flatten().next().unwrap();
    assert_eq!(committed.version, stored.version + 1);
    assert_eq!(
        committed.summary.account_label.as_deref(),
        Some(committed.principal_fingerprint.as_str())
    );
    assert_eq!(committed.payload["token"], committed.principal_fingerprint);
    assert_eq!(root.vault().get(&stored.id).unwrap(), Some(committed));
    root.vault().delete(&stored.id).unwrap();
    assert_eq!(
        root.vault()
            .cas_update_payload(&stored.id, stored.version + 1, Value::Null, None, None)
            .unwrap(),
        None
    );
}

#[derive(Default)]
struct Probe {
    endpoint: Mutex<Option<String>>,
    resolve_calls: Mutex<Vec<AuthResolveRequest>>,
    sign_calls: Mutex<Vec<AuthSignRequest>>,
    discovery_calls: Mutex<Vec<AuthDiscoverModelsRequest>>,
    flow_starts: AtomicUsize,
    short_lived_initial: bool,
    unchanged_on_refresh: bool,
    fail_refresh: bool,
    refresh_in_signer: bool,
    pause_refresh: Option<RefreshGate>,
}

#[derive(Default)]
struct RefreshGate {
    started: Notify,
    resume: Notify,
}

struct AuthPlugin {
    descriptor: AuthMethodDescriptor,
    probe: Arc<Probe>,
}

fn descriptor(signing: bool, refresh: bool) -> AuthMethodDescriptor {
    AuthMethodDescriptor {
        id: METHOD.parse().unwrap(),
        display_name: "Fixture login".into(),
        description: String::new(),
        owner_plugin: None,
        requires_credential: true,
        config_schema: SettingsContract::empty_object("Auth config", ""),
        login_flows: vec![AuthFlowDescriptor {
            id: "form".into(),
            label: "Sign in".into(),
            description: None,
            kind: AuthFlowKind::Form,
            input_schema: None,
        }],
        compatible_protocols: vec!["openai_responses".into()],
        supports_request_signing: signing,
        supports_model_discovery: true,
        supports_refresh: refresh,
        dialect: None,
        allowed_auth_origins: vec!["https://login.example.test".into()],
        allowed_endpoint_hosts: vec!["*.api.example.test".into(), "127.0.0.1".into()],
    }
}

#[async_trait]
impl Plugin for AuthPlugin {
    fn manifest(&self) -> PluginManifest {
        let mut manifest = PluginManifest::new("test", "auth", "1.0.0");
        manifest.services.exports.push(provider_auth_export(
            self.descriptor.supports_request_signing,
            self.descriptor.supports_model_discovery,
            false,
        ));
        manifest
    }

    async fn service_invoke(&self, input: PluginServiceInvokeInput) -> PluginResult<Value> {
        dispatch_provider_auth_service(self, input).await
    }
}

#[async_trait]
impl ProviderAuthPluginHandler for AuthPlugin {
    async fn describe(
        &self,
        _: agena_provider::ProviderAuthDescribeRequest,
    ) -> PluginResult<agena_provider::ProviderAuthDescribeResponse> {
        Ok(agena_provider::ProviderAuthDescribeResponse {
            methods: vec![self.descriptor.clone()],
        })
    }

    async fn flow_start(&self, request: AuthFlowStartRequest) -> PluginResult<AuthFlowStep> {
        assert_eq!(request.flow_id, "form");
        self.probe.flow_starts.fetch_add(1, Ordering::Relaxed);
        Ok(AuthFlowStep::PromptForm {
            flow_state: json!({"server_nonce": PRIVATE_FLOW_STATE}),
            title: "Enter key".into(),
            description: None,
            schema: SettingsContract::empty_object("Key", ""),
        })
    }

    async fn flow_continue(&self, request: AuthFlowContinueRequest) -> PluginResult<AuthFlowStep> {
        assert_eq!(request.flow_id, "form");
        assert_eq!(
            request.flow_state,
            json!({"server_nonce": PRIVATE_FLOW_STATE})
        );
        Ok(AuthFlowStep::Completed {
            credential_payload: json!({"token": request.form_values["key"]}),
            summary: summary("New account"),
            principal_fingerprint: PRINCIPAL.into(),
        })
    }

    async fn resolve(&self, request: AuthResolveRequest) -> PluginResult<AuthResolveResponse> {
        self.probe
            .resolve_calls
            .lock()
            .unwrap()
            .push(request.clone());
        if request.force_refresh
            && let Some(gate) = &self.probe.pause_refresh
        {
            gate.started.notify_one();
            gate.resume.notified().await;
        }
        if request.force_refresh && self.probe.fail_refresh {
            return Err(PluginError::from_kind(
                PluginErrorKind::Timeout,
                "fixture auth timeout",
            ));
        }
        let stored = request.credential_payload.as_ref().unwrap()["token"]
            .as_str()
            .unwrap();
        let rotate = request.force_refresh
            && !self.probe.unchanged_on_refresh
            && !self.probe.refresh_in_signer
            && stored == INITIAL_TOKEN;
        let token = if rotate { ROTATED_TOKEN } else { stored };
        let expires_at_ms = if token == INITIAL_TOKEN && self.probe.short_lived_initial {
            Some(super::vault::now_ms() + 30_000)
        } else {
            None
        };
        Ok(AuthResolveResponse {
            headers: BTreeMap::from([("X-Vendor-Proof".into(), token.into())]),
            query_params: BTreeMap::from([("vendor_key".into(), token.into())]),
            endpoint_override: self.probe.endpoint.lock().unwrap().clone(),
            expires_at_ms,
            principal_fingerprint: PRINCIPAL.into(),
            updated_credential_payload: rotate.then(|| json!({"token": token})),
            updated_summary: rotate.then(|| summary("Refreshed")),
        })
    }

    async fn sign_request(&self, request: AuthSignRequest) -> PluginResult<AuthSignResponse> {
        let stored = request.credential_payload.as_ref().unwrap()["token"]
            .as_str()
            .unwrap();
        let rotate =
            self.probe.refresh_in_signer && request.force_refresh && stored == INITIAL_TOKEN;
        let token = if rotate { ROTATED_TOKEN } else { stored };
        let response = AuthSignResponse {
            set_headers: BTreeMap::from([
                ("x-signature".into(), request.body_sha256.clone()),
                ("x-signer-proof".into(), token.into()),
            ]),
            remove_headers: vec!["X-Remove-Me".into()],
            principal_fingerprint: PRINCIPAL.into(),
            updated_credential_payload: rotate.then(|| json!({"token": token})),
            updated_summary: None,
        };
        self.probe.sign_calls.lock().unwrap().push(request);
        Ok(response)
    }

    async fn discover_models(
        &self,
        request: AuthDiscoverModelsRequest,
    ) -> PluginResult<AuthDiscoverModelsResponse> {
        self.probe.discovery_calls.lock().unwrap().push(request);
        Ok(AuthDiscoverModelsResponse {
            models: vec![Model::new("fixture", "plugin-model")],
        })
    }
}

async fn plugin_host(
    root: &Path,
    probe: Arc<Probe>,
    signing: bool,
    refresh: bool,
) -> Arc<PluginHost> {
    PluginHost::new(PluginHostBuildConfig {
        static_plugins: vec![StaticPluginRegistration::new(
            PLUGIN.parse().unwrap(),
            AuthPlugin {
                descriptor: descriptor(signing, refresh),
                probe,
            },
        )],
        config: PluginsConfig {
            list: [(PLUGIN.into(), ConfiguredPlugin::static_default())].into(),
            ..Default::default()
        },
        workspace_root: root.to_owned(),
        agena_version: "test".into(),
        callback_base_url: None,
        host_client: None,
        previous: None,
        previous_plugins: Default::default(),
    })
    .await
    .unwrap()
}

async fn registry(host: &Arc<PluginHost>) -> AuthMethodRegistry {
    let mut registry = AuthMethodRegistry::new();
    assert!(registry.register_from_plugin_host(host).await.is_empty());
    assert_eq!(
        registry.list_descriptors()[0].owner_plugin.as_deref(),
        Some(PLUGIN)
    );
    registry
}

fn managed(
    registry: &AuthMethodRegistry,
    vault: &Arc<CredentialVault>,
    id: CredentialId,
    explicit_base_url: Option<&str>,
) -> ManagedCredential {
    ManagedCredential::new(
        registry.get(&METHOD.parse().unwrap()).unwrap(),
        vault.clone(),
        Some(id),
        BTreeMap::new(),
        explicit_base_url.map(str::to_owned),
    )
}

#[tokio::test]
async fn flow_keeps_state_and_payload_private_and_stages_the_completed_credential() {
    let root = TestRoot::new();
    let vault = root.vault();
    let probe = Arc::new(Probe::default());
    let host = plugin_host(&root.0, probe.clone(), false, true).await;
    let registry = registry(&host).await;
    let engine = AuthFlowEngine::new();
    let input = AuthFlowStartInput {
        method_id: METHOD.parse().unwrap(),
        flow_id: "form".into(),
        config: BTreeMap::new(),
        form_values: BTreeMap::new(),
        redirect_uri: None,
        existing_credential_id: None,
        staged: true,
    };
    for invalid in [
        AuthFlowStartInput {
            method_id: "unknown.method".parse().unwrap(),
            ..input.clone()
        },
        AuthFlowStartInput {
            flow_id: "unknown_flow".into(),
            ..input.clone()
        },
    ] {
        assert!(matches!(
            engine.start_flow(&registry, &vault, invalid).await,
            Err(AuthFlowError::InvalidInput(_))
        ));
    }
    let missing = AuthFlowStartInput {
        existing_credential_id: Some(CredentialId::generate()),
        ..input.clone()
    };
    assert!(matches!(
        engine.start_flow(&registry, &vault, missing).await,
        Err(AuthFlowError::NotFound(_))
    ));
    let foreign = vault
        .create_active(
            input.method_id.clone(),
            Some("test.other".into()),
            summary("Other account"),
            PRINCIPAL.into(),
            json!({"token": "other-private"}),
        )
        .unwrap();
    let rejected = engine
        .start_flow(
            &registry,
            &vault,
            AuthFlowStartInput {
                existing_credential_id: Some(foreign.id),
                ..input.clone()
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(rejected, AuthFlowError::InvalidInput(message) if message.contains("not owned"))
    );
    assert_eq!(probe.flow_starts.load(Ordering::Relaxed), 0);

    let started = engine
        .start_flow(&registry, &vault, input.clone())
        .await
        .unwrap();
    assert_ne!(started.flow_id, input.flow_id);
    assert!(matches!(
        started.step,
        PublicAuthFlowStep::PromptForm { .. }
    ));
    assert_eq!(started.credential, None);
    let wire = serde_json::to_string(&started).unwrap();
    assert!(!wire.contains(PRIVATE_FLOW_STATE));
    assert!(!wire.contains("flow_state"));
    let result = engine
        .continue_flow(
            &registry,
            &vault,
            &started.flow_id,
            AuthFlowContinueInput {
                form_values: BTreeMap::from([("key".into(), json!(INITIAL_TOKEN))]),
                ..AuthFlowContinueInput::default()
            },
        )
        .await
        .unwrap();
    let wire = serde_json::to_string(&result).unwrap();
    for secret in [
        "flow_state",
        "credential_payload",
        INITIAL_TOKEN,
        PRIVATE_FLOW_STATE,
    ] {
        assert!(!wire.contains(secret));
    }
    let metadata = result.credential.unwrap();
    assert_eq!(
        result.step,
        PublicAuthFlowStep::Completed {
            credential_id: metadata.id.clone(),
            summary: metadata.summary.clone()
        }
    );
    assert!(matches!(
        metadata.state,
        CredentialLifecycleState::Staged { .. }
    ));
    let stored = vault
        .get_for_owner(&metadata.id, &input.method_id, Some(PLUGIN))
        .unwrap()
        .unwrap();
    assert_eq!(stored.metadata(), metadata);
    assert_eq!(stored.payload, json!({"token": INITIAL_TOKEN}));
    assert_eq!(
        vault.promote_staged(&metadata.id).unwrap().state,
        CredentialLifecycleState::Active
    );
    assert!(!engine.cancel_flow(&started.flow_id).await);
    assert!(matches!(
        engine
            .continue_flow(
                &registry,
                &vault,
                &started.flow_id,
                AuthFlowContinueInput::default()
            )
            .await,
        Err(AuthFlowError::NotFound(_))
    ));

    let cancel = engine.start_flow(&registry, &vault, input).await.unwrap();
    assert!(engine.cancel_flow(&cancel.flow_id).await);
    assert!(matches!(
        engine
            .continue_flow(
                &registry,
                &vault,
                &cancel.flow_id,
                AuthFlowContinueInput::default()
            )
            .await,
        Err(AuthFlowError::NotFound(_))
    ));
}

#[test]
fn endpoint_scope_checks_absolute_urls_wildcard_boundaries_and_loopback() {
    let allowed = [
        "*.example.test".into(),
        "localhost".into(),
        "::1".into(),
        "127.0.0.1".into(),
    ];
    let explicit = Some("https://configured.test/original");
    for url in [
        "https://region.api.EXAMPLE.TEST/v1",
        "https://configured.test:9443/v1",
        "http://localhost:3000/v1",
        "http://[::1]:3000/v1",
        "http://127.0.0.1:3000/v1",
    ] {
        assert!(
            validate_endpoint_override(url, &allowed, explicit).is_ok(),
            "{url}"
        );
    }
    for url in [
        "https://example.test",
        "https://a.example.test.evil.test",
        "https://fakeexample.test",
        "http://a.example.test",
        "http://configured.test",
        "http://localhost..",
        "https://name:password@a.example.test",
        "https://@a.example.test",
        "https:///a.example.test",
        "//a.example.test",
        "ftp://a.example.test",
    ] {
        assert!(
            validate_endpoint_override(url, &allowed, explicit).is_err(),
            "{url}"
        );
    }
}

#[tokio::test]
async fn plugin_registry_and_vault_isolate_rpc_access_and_enforce_endpoint_scope() {
    let root = TestRoot::new();
    let vault = root.vault();
    let probe = Arc::new(Probe::default());
    let host = plugin_host(&root.0, probe.clone(), false, true).await;
    let mut registry = registry(&host).await;
    let errors = registry.register_from_plugin_host(&host).await;
    assert_eq!(errors.len(), 1);
    assert_eq!(errors[0].plugin_id, PLUGIN);
    assert_eq!(errors[0].method_id.as_ref().unwrap().as_ref(), METHOD);
    assert!(
        matches!(&errors[0].error, ProviderError::Config(message) if message.contains("already registered"))
    );

    let stored = active(&vault);
    let foreign = vault
        .create_active(
            stored.method_id.clone(),
            Some("test.other".into()),
            summary("Other"),
            PRINCIPAL.into(),
            json!({"token": "unseen"}),
        )
        .unwrap();
    let wrong_owner = managed(&registry, &vault, foreign.id, None);
    assert!(
        matches!(wrong_owner.resolve_auth(false, AuthResolveReason::Initial).await,
        Err(ProviderError::Config(message)) if message.contains("not owned"))
    );
    assert!(probe.resolve_calls.lock().unwrap().is_empty());
    assert!(
        wrong_owner
            .discover_models("openai_responses", None)
            .await
            .is_err()
    );
    assert!(probe.discovery_calls.lock().unwrap().is_empty());

    let allowed_override = "https://cluster.api.example.test/v1";
    let explicit_override = "https://relay.example.test/v2";
    let managed = managed(
        &registry,
        &vault,
        stored.id.clone(),
        Some("https://relay.example.test/v1"),
    );
    *probe.endpoint.lock().unwrap() = Some("https://blocked.example.test/v2".into());
    assert!(
        matches!(managed.resolve_auth(true, AuthResolveReason::ManualRefresh).await,
        Err(ProviderError::Config(message)) if message.contains("host is not allowed"))
    );
    assert_eq!(vault.get(&stored.id).unwrap().unwrap(), stored);
    for endpoint in [allowed_override, explicit_override] {
        managed.invalidate_cache();
        *probe.endpoint.lock().unwrap() = Some(endpoint.into());
        let resolved = managed
            .resolve_auth(false, AuthResolveReason::Initial)
            .await
            .unwrap();
        assert_eq!(resolved.endpoint_override.as_deref(), Some(endpoint));
        assert!(!format!("{resolved:?}").contains(INITIAL_TOKEN));
    }

    assert_eq!(
        managed
            .discover_models("openai_responses", None)
            .await
            .unwrap(),
        [Model::new("fixture", "plugin-model")]
    );
    let calls = probe.discovery_calls.lock().unwrap();
    assert_eq!(
        calls[0].base_url.as_deref(),
        Some("https://relay.example.test/v1")
    );
    assert_eq!(
        calls[0].credential_payload.as_ref().unwrap()["token"],
        INITIAL_TOKEN
    );
}

#[tokio::test]
async fn managed_credential_coalesces_near_expiry_refresh_and_keeps_the_same_prompt_scope() {
    let root = TestRoot::new();
    let vault = root.vault();
    let stored = active(&vault);
    let probe = Arc::new(Probe {
        short_lived_initial: true,
        pause_refresh: Some(RefreshGate::default()),
        ..Probe::default()
    });
    let host = plugin_host(&root.0, probe.clone(), false, true).await;
    let registry = registry(&host).await;
    let credential = managed(&registry, &vault, stored.id.clone(), None);
    let scope = credential.prompt_cache_scope();
    assert_eq!(
        scope,
        format!(
            "{METHOD}:{}",
            hex::encode(Sha256::digest(PRINCIPAL.as_bytes()))
        )
    );
    assert_eq!(
        credential
            .resolve_auth(false, AuthResolveReason::Initial)
            .await
            .unwrap()
            .headers["X-Vendor-Proof"],
        INITIAL_TOKEN
    );
    let gate = probe.pause_refresh.as_ref().unwrap();

    // The provider exchange may rotate the token even if its HTTP caller exits.
    let original = tokio::spawn({
        let credential = credential.clone();
        async move {
            credential
                .resolve_auth(false, AuthResolveReason::Initial)
                .await
        }
    });
    timeout(IO_TIMEOUT, gate.started.notified()).await.unwrap();
    original.abort();
    assert!(original.await.unwrap_err().is_cancelled());
    let resolve = || credential.resolve_auth(false, AuthResolveReason::Initial);
    gate.resume.notify_one();
    let (left, right) = tokio::join!(resolve(), resolve());
    for resolved in [left.unwrap(), right.unwrap()] {
        assert_eq!(resolved.headers["X-Vendor-Proof"], ROTATED_TOKEN);
        assert_eq!(resolved.credential_version, Some(stored.version + 1));
    }
    for _ in 0..3 {
        let cached = credential
            .resolve_auth(false, AuthResolveReason::Initial)
            .await
            .unwrap();
        assert_eq!(cached.headers["X-Vendor-Proof"], ROTATED_TOKEN);
        assert_eq!(credential.prompt_cache_scope(), scope);
    }
    let requests = probe.resolve_calls.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert_eq!(requests[0].reason, AuthResolveReason::Initial);
    assert_eq!(requests[1].reason, AuthResolveReason::ExpiringSoon);
    assert!(requests[1].force_refresh);
    let rotated = vault.get(&stored.id).unwrap().unwrap();
    assert_eq!(rotated.version, stored.version + 1);
    assert_eq!(rotated.payload["token"], ROTATED_TOKEN);
    assert_eq!(rotated.summary, summary("Refreshed"));
}

#[tokio::test]
async fn concurrent_refresh_waiters_share_a_failure_without_rotating_the_payload() {
    let root = TestRoot::new();
    let vault = root.vault();
    let stored = active(&vault);
    let probe = Arc::new(Probe {
        fail_refresh: true,
        pause_refresh: Some(RefreshGate::default()),
        ..Probe::default()
    });
    let host = plugin_host(&root.0, probe.clone(), false, true).await;
    let registry = registry(&host).await;
    let credential = managed(&registry, &vault, stored.id.clone(), None);
    let gate = probe.pause_refresh.as_ref().unwrap();
    let refresh = || credential.resolve_auth(true, AuthResolveReason::ManualRefresh);
    let release = async {
        gate.started.notified().await;
        gate.resume.notify_one();
    };
    let (left, right, ()) = timeout(IO_TIMEOUT, async {
        tokio::join!(refresh(), refresh(), release)
    })
    .await
    .unwrap();
    for failure in [left.unwrap_err(), right.unwrap_err()] {
        assert_eq!(
            failure.provider_error_kind(),
            Some(ProviderErrorKind::Timeout)
        );
        assert!(failure.retryable());
    }
    assert_eq!(probe.resolve_calls.lock().unwrap().len(), 1);
    assert_eq!(vault.get(&stored.id).unwrap().unwrap(), stored);
}

async fn request_head_and_body(listener: &TcpListener) -> (TcpStream, String, Vec<u8>) {
    let (socket, _) = timeout(IO_TIMEOUT, listener.accept())
        .await
        .unwrap()
        .unwrap();
    let mut socket = BufReader::new(socket);
    let mut head = String::new();
    loop {
        let mut line = String::new();
        assert!(
            timeout(IO_TIMEOUT, socket.read_line(&mut line))
                .await
                .unwrap()
                .unwrap()
                > 0
        );
        head.push_str(&line);
        if line == "\r\n" {
            break;
        }
    }
    let size = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map_or(0, |length| length.parse().unwrap());
    let mut body = vec![0; size];
    timeout(IO_TIMEOUT, socket.read_exact(&mut body))
        .await
        .unwrap()
        .unwrap();
    (socket.into_inner(), head, body)
}

async fn reply(mut socket: TcpStream, status: u16) {
    let message =
        format!("HTTP/1.1 {status} Fixture\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    socket.write_all(message.as_bytes()).await.unwrap();
}

fn local_client() -> reqwest::Client {
    reqwest::Client::builder()
        .no_proxy()
        .timeout(IO_TIMEOUT)
        .build()
        .unwrap()
}

#[tokio::test]
async fn http_401_refreshes_via_rpc_and_replays_with_committed_header_and_query_auth() {
    let root = TestRoot::new();
    let vault = root.vault();
    let stored = active(&vault);
    let probe = Arc::new(Probe::default());
    let host = plugin_host(&root.0, probe.clone(), false, true).await;
    let registry = registry(&host).await;
    let credential = managed(&registry, &vault, stored.id.clone(), None);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    *probe.endpoint.lock().unwrap() =
        Some(format!("http://{}/gateway", listener.local_addr().unwrap()));
    let server_vault = vault.clone();
    let id = stored.id.clone();
    let peer = tokio::spawn(async move {
        for (token, status) in [(INITIAL_TOKEN, 401), (ROTATED_TOKEN, 200)] {
            let (socket, head, _) = request_head_and_body(&listener).await;
            assert!(
                head.starts_with(&format!("GET /gateway/models?keep=1&vendor_key={token} ")),
                "{head}"
            );
            assert_eq!(
                head.lines()
                    .filter(|line| line.starts_with("x-vendor-proof:"))
                    .collect::<Vec<_>>(),
                [format!("x-vendor-proof: {token}")]
            );
            assert_eq!(
                server_vault.get(&id).unwrap().unwrap().payload["token"],
                token
            );
            reply(socket, status).await;
        }
    });
    let client = local_client();
    let response =
        send_with_credential_refresh_protected("fixture", &credential, &[], |override_url| {
            Ok(client
                .get(format!(
                    "{}/models?keep=1&vendor_key=old&vendor_key=also-old",
                    override_url.unwrap()
                ))
                .header("x-vendor-proof", "stale"))
        })
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    peer.await.unwrap();
    let calls = probe.resolve_calls.lock().unwrap();
    assert_eq!(calls.len(), 2);
    assert!(!calls[0].force_refresh);
    assert!(calls[1].force_refresh);
    assert_eq!(calls[1].reason, AuthResolveReason::Unauthorized401);
    let record = vault.get(&stored.id).unwrap().unwrap();
    assert_eq!(record.version, stored.version + 1);
    assert_eq!(record.payload["token"], ROTATED_TOKEN);
}

#[tokio::test]
async fn http_401_does_not_replay_unchanged_or_nonrefreshable_auth() {
    let root = TestRoot::new();
    let vault = root.vault();
    let stored = active(&vault);
    for refresh in [false, true] {
        let probe = Arc::new(Probe {
            unchanged_on_refresh: true,
            ..Probe::default()
        });
        let host = plugin_host(&root.0, probe.clone(), false, refresh).await;
        let registry = registry(&host).await;
        let credential = managed(&registry, &vault, stored.id.clone(), None);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        let peer = tokio::spawn(async move {
            let (socket, head, _) = request_head_and_body(&listener).await;
            assert!(head.contains(&format!("x-vendor-proof: {INITIAL_TOKEN}")));
            reply(socket, 401).await;
        });
        let client = local_client();
        let mut builds = 0;
        let response = send_with_auth_replay("fixture", &credential, &[], |_| {
            builds += 1;
            Ok(client.get(&url))
        })
        .await
        .unwrap();
        assert_eq!(response.status(), 401);
        assert_eq!(builds, 1);
        assert_eq!(
            probe.resolve_calls.lock().unwrap().len(),
            1 + usize::from(refresh)
        );
        assert_eq!(
            vault.get(&stored.id).unwrap().unwrap().version,
            stored.version
        );
        peer.await.unwrap();
    }
}

struct SigningHeaderPolicy {
    inject_auth: bool,
    calls: AtomicUsize,
}

impl ProviderRequestHeaderHook for SigningHeaderPolicy {
    fn resolve(
        &self,
        _provider_id: &str,
        mut headers: BTreeMap<String, String>,
        _cancellation: Option<tokio_util::sync::CancellationToken>,
    ) -> std::pin::Pin<
        Box<dyn Future<Output = Result<BTreeMap<String, String>, ProviderError>> + Send + '_>,
    > {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::Relaxed);
            assert!(!headers.contains_key("x-vendor-proof"));
            assert!(!headers.contains_key("x-signature"));
            headers.insert("x-policy".into(), "signed-after-policy".into());
            if self.inject_auth {
                headers.insert("X-VENDOR-PROOF".into(), "forged".into());
            }
            Ok(headers)
        })
    }
}

#[tokio::test]
async fn signing_uses_the_final_request_and_only_its_body_digest_on_both_attempts() {
    let root = TestRoot::new();
    let vault = root.vault();
    let stored = active(&vault);
    let probe = Arc::new(Probe {
        refresh_in_signer: true,
        ..Probe::default()
    });
    let host = plugin_host(&root.0, probe.clone(), true, true).await;
    let registry = registry(&host).await;
    let credential = managed(&registry, &vault, stored.id.clone(), None);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/chat", listener.local_addr().unwrap());
    let body = br#"{"private":"body-canary"}"#;
    let digest = hex::encode(Sha256::digest(body));
    let peer_digest = digest.clone();
    let peer = tokio::spawn(async move {
        for (token, status) in [(INITIAL_TOKEN, 401), (ROTATED_TOKEN, 200)] {
            let (socket, head, wire_body) = request_head_and_body(&listener).await;
            assert_eq!(wire_body, body);
            assert!(
                head.starts_with(&format!("POST /chat?vendor_key={token} ")),
                "{head}"
            );
            assert!(head.contains(&format!("x-vendor-proof: {token}")), "{head}");
            assert!(
                head.contains(&format!("x-signature: {peer_digest}")),
                "{head}"
            );
            assert!(head.contains(&format!("x-signer-proof: {token}")), "{head}");
            assert!(head.contains("x-policy: signed-after-policy"), "{head}");
            assert!(!head.contains("x-remove-me"), "{head}");
            reply(socket, status).await;
        }
        listener
    });

    let client = local_client();
    let send = || {
        send_with_auth_replay("fixture", &credential, &[], |_| {
            Ok(client
                .post(&url)
                .header("x-remove-me", "before-signing")
                .body(body.to_vec()))
        })
    };
    let hook = Arc::new(SigningHeaderPolicy {
        inject_auth: false,
        calls: AtomicUsize::new(0),
    });
    let response = with_request_header_hook(hook.clone(), send())
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(hook.calls.load(Ordering::Relaxed), 3);
    let listener = peer.await.unwrap();
    {
        let sign_calls = probe.sign_calls.lock().unwrap();
        assert_eq!(sign_calls.len(), 3);
        assert!(!sign_calls[0].force_refresh);
        assert!(sign_calls[1].force_refresh);
        assert!(!sign_calls[2].force_refresh);
        for (request, token) in sign_calls
            .iter()
            .zip([INITIAL_TOKEN, INITIAL_TOKEN, ROTATED_TOKEN])
        {
            assert_eq!(request.body_sha256, digest);
            assert_eq!(request.method, "POST");
            assert_eq!(request.url, format!("{url}?vendor_key={token}"));
            assert_eq!(request.headers["x-policy"], "signed-after-policy");
            assert!(
                !serde_json::to_string(request)
                    .unwrap()
                    .contains("body-canary")
            );
        }
    }
    assert_eq!(
        vault.get(&stored.id).unwrap().unwrap().payload["token"],
        ROTATED_TOKEN
    );

    let rejected = with_request_header_hook(
        Arc::new(SigningHeaderPolicy {
            inject_auth: true,
            calls: AtomicUsize::new(0),
        }),
        send(),
    )
    .await
    .unwrap_err();
    assert!(
        matches!(rejected, ProviderError::Config(message) if message.contains("cannot set authentication"))
    );
    assert_eq!(probe.sign_calls.lock().unwrap().len(), 3);
    assert!(
        timeout(Duration::from_millis(30), listener.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn draft_probe_uses_staged_vault_reference_and_resolved_adapter_settings() {
    let root = TestRoot::new();
    let vault = root.vault();
    let staged = vault
        .create_staged(
            METHOD.parse().unwrap(),
            Some(PLUGIN.into()),
            summary("Draft"),
            PRINCIPAL.into(),
            json!({"token": INITIAL_TOKEN}),
            DEFAULT_STAGED_CREDENTIAL_TTL_MS,
        )
        .unwrap();
    let host = plugin_host(&root.0, Arc::new(Probe::default()), false, true).await;
    let registry = registry(&host).await;
    let mut draft = ProviderConfigDraft::new_empty();
    draft.provider_id = "fixture".into();
    draft.endpoint.base_url = Some("https://relay.example.test".into());
    draft.auth.method = staged.method_id.clone();
    draft.auth.credential_id = Some(staged.id.clone());
    draft
        .adapters
        .entry("openai_responses".into())
        .or_default()
        .user_agent_edit = Some(ProviderDraftUserAgentEdit::Custom {
        user_agent: "fixture/2".into(),
    });
    let method = registry.get(&staged.method_id).unwrap();
    let request = draft
        .build_listing_request(&["openai_responses".into()], Some(method.descriptor()))
        .unwrap();
    let target = draft_provider_adapter_models_target(&request, &registry, vault.clone()).unwrap();
    let adapter = &target.config.adapters[&ProviderKind::OpenAiResponses];
    assert!(adapter.enabled);
    let ProviderAdapterDefinition::OpenAiResponses(adapter) = &adapter.definition else {
        panic!("expected OpenAI Responses adapter")
    };
    assert_eq!(adapter.user_agent.as_deref(), Some("fixture/2"));
    assert_eq!(target.credential.credential_id(), Some(&staged.id));
    assert_eq!(
        target
            .credential
            .discover_models("openai_responses", None)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        matches!(managed_provider_credential("fixture", &target.config, &registry, vault.clone()),
        Err(ProviderError::Config(message)) if message.contains("must be promoted"))
    );
    let mut invalid = target.config.clone();
    invalid.auth.config.insert("unknown".into(), json!(true));
    assert!(
        matches!(registry.validate_provider_config("fixture", &invalid),
        Err(ProviderError::Config(message)) if message.contains("invalid config"))
    );
    invalid.auth.config.clear();
    invalid.adapters.insert(
        ProviderKind::Anthropic,
        invalid.adapters[&ProviderKind::OpenAiResponses].clone(),
    );
    assert!(
        matches!(registry.validate_provider_config("fixture", &invalid),
        Err(ProviderError::Config(message)) if message.contains("does not support adapter anthropic"))
    );
    vault.promote_staged(&staged.id).unwrap();
    assert!(managed_provider_credential("fixture", &target.config, &registry, vault).is_ok());
}
