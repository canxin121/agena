use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use agena_domain::Model;
use agena_plugin_contracts::SettingsContract;
use agena_provider::{
    AdapterDialectPatch, AnthropicDialectProfile, AuthDiscoverModelsRequest,
    AuthDiscoverModelsResponse, AuthFlowContinueRequest, AuthFlowStartRequest, AuthFlowStep,
    AuthMethodDescriptor, AuthMethodId, AuthResolveReason, AuthResolveRequest, AuthResolveResponse,
    AuthSignRequest, AuthSignResponse, DialectRequestRules, DraftProviderModelListingRequest,
    ProviderCapabilityFamilyConfig, ProviderProtocolPathsConfig, TokenLimitField,
};
use agena_runtime_provider::{ProviderAuthMethod, config_support::managed_provider_credential};
use async_trait::async_trait;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use super::*;
use crate::{
    ProviderError,
    test_support::{TestAuth, client, peer, provider, request, summary},
};

struct CorporateAuth {
    descriptor: AuthMethodDescriptor,
    endpoint: String,
    resolves: AtomicUsize,
    signatures: AtomicUsize,
    discovery: AtomicUsize,
}

impl CorporateAuth {
    fn new(endpoint: String) -> Self {
        Self {
            descriptor: AuthMethodDescriptor {
                id: "corporate.sso".parse().unwrap(),
                display_name: "Corporate SSO".into(),
                description: "Test auth method".into(),
                owner_plugin: Some("corporate".into()),
                requires_credential: true,
                config_schema: SettingsContract::empty_object("Corporate SSO", ""),
                login_flows: Vec::new(),
                compatible_protocols: vec![
                    "openai_responses".into(),
                    "anthropic".into(),
                    "amazon_bedrock".into(),
                ],
                supports_request_signing: true,
                supports_model_discovery: true,
                supports_refresh: false,
                allowed_auth_origins: Vec::new(),
                allowed_endpoint_hosts: vec!["127.0.0.1".into()],
                dialect: Some(AdapterDialectPatch {
                    default_base_url: Some("https://configured.example".into()),
                    default_protocol_paths: Some(ProviderProtocolPathsConfig {
                        openai: "/corporate/v7".into(),
                        anthropic: "/messages/v3".into(),
                        ..Default::default()
                    }),
                    capability_family: Some(ProviderCapabilityFamilyConfig::OpenAiCompatible),
                    anthropic_profile: Some(AnthropicDialectProfile::GithubCopilot),
                    request_rules: DialectRequestRules {
                        require_instructions: Some(true),
                        token_limit_field: Some(TokenLimitField::MaxTokens),
                        strip_fields: vec!["store".into()],
                        static_headers: [
                            ("x-corporate-default".into(), "method-default".into()),
                            ("x-override".into(), "method-value".into()),
                            ("x-remove-before-send".into(), "before-signing".into()),
                        ]
                        .into(),
                        ..Default::default()
                    },
                    ..Default::default()
                }),
            },
            endpoint,
            resolves: AtomicUsize::new(0),
            signatures: AtomicUsize::new(0),
            discovery: AtomicUsize::new(0),
        }
    }

    fn token(payload: Option<&Value>) -> &str {
        payload
            .and_then(|payload| payload.get("token"))
            .and_then(Value::as_str)
            .unwrap()
    }
}

#[async_trait]
impl ProviderAuthMethod for CorporateAuth {
    fn descriptor(&self) -> &AuthMethodDescriptor {
        &self.descriptor
    }

    async fn flow_start(&self, _: AuthFlowStartRequest) -> Result<AuthFlowStep, ProviderError> {
        Err(ProviderError::Config("no test login flow".into()))
    }

    async fn flow_continue(
        &self,
        _: AuthFlowContinueRequest,
    ) -> Result<AuthFlowStep, ProviderError> {
        Err(ProviderError::Config("no test login flow".into()))
    }

    async fn resolve(&self, req: AuthResolveRequest) -> Result<AuthResolveResponse, ProviderError> {
        self.resolves.fetch_add(1, Ordering::Relaxed);
        let token = Self::token(req.credential_payload.as_ref());
        Ok(AuthResolveResponse {
            headers: BTreeMap::from([
                ("X-Corp-Token".into(), token.into()),
                (
                    "Authorization".into(),
                    "Bearer explicit-plugin-token".into(),
                ),
            ]),
            query_params: BTreeMap::from([("tenant".into(), "billing & support".into())]),
            endpoint_override: Some(self.endpoint.clone()),
            expires_at_ms: None,
            principal_fingerprint: "corporate-account".into(),
            updated_credential_payload: None,
            updated_summary: None,
        })
    }

    async fn sign_request(&self, req: AuthSignRequest) -> Result<AuthSignResponse, ProviderError> {
        self.signatures.fetch_add(1, Ordering::Relaxed);
        assert_eq!(req.method, "POST");
        assert!(req.url.starts_with(&self.endpoint));
        let url = url::Url::parse(&req.url).unwrap();
        assert!(
            url.query_pairs()
                .any(|(key, value)| key == "tenant" && value == "billing & support")
        );
        assert_eq!(
            req.headers["x-corp-token"],
            Self::token(req.credential_payload.as_ref())
        );
        assert_eq!(req.headers["x-remove-before-send"], "before-signing");
        Ok(AuthSignResponse {
            set_headers: BTreeMap::from([("x-corp-body-hash".into(), req.body_sha256)]),
            remove_headers: vec!["X-Remove-Before-Send".into()],
            principal_fingerprint: "corporate-account".into(),
            updated_credential_payload: None,
            updated_summary: None,
        })
    }

    async fn discover_models(
        &self,
        req: AuthDiscoverModelsRequest,
    ) -> Result<AuthDiscoverModelsResponse, ProviderError> {
        self.discovery.fetch_add(1, Ordering::Relaxed);
        assert!(req.base_url.as_deref().unwrap().starts_with(&self.endpoint));
        let id = format!(
            "{}-{}",
            req.protocol,
            Self::token(req.credential_payload.as_ref())
        );
        Ok(AuthDiscoverModelsResponse {
            models: vec![Model::new("corporate", id)],
        })
    }
}

#[tokio::test]
async fn plugin_auth_dialect_signing_and_discovery_flow_through_the_registry() {
    let (base, http) = peer(vec![
        ("200 OK", json!({
            "id":"response","model":"gpt-proxy","status":"completed",
            "output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"openai text"}]}]
        })),
        ("200 OK", json!({"model":"claude-proxy","stop_reason":"end_turn","content":[{"type":"text","text":"anthropic text"}]})),
        ("200 OK", json!({
            "output":{"message":{"role":"assistant","content":[{"text":"bedrock text"}]}},
            "stopReason":"end_turn", "usage":{"inputTokens":1,"outputTokens":2,"totalTokens":3}
        })),
    ]).await;
    let mut fixture = TestAuth::new();
    let method = Arc::new(CorporateAuth::new(base.clone()));
    fixture.registry.register(method.clone()).unwrap();
    let credential = fixture
        .vault
        .create_active(
            method.descriptor.id.clone(),
            method.descriptor.owner_plugin.clone(),
            summary("Corporate"),
            "corporate-account".into(),
            json!({"token":"vault-token"}),
        )
        .unwrap();
    let config = provider(json!({
        "endpoint":{"base_url":"https://ignored.example"},
        "auth":{"method":"corporate.sso", "credential_id":credential.id},
        "dialect":{"request_rules":{
            "static_headers":{"X-Override":"provider-value"}, "strip_fields":["parallel_tool_calls"],
            "initiator_header":"x-session-initiator"
        }},
        "adapters":{
            "openai_responses":{"auth_header":"x-configured-key","auth_scheme":"Different","models":{"gpt-proxy":{}}},
            "anthropic":{"auth_header":"x-other-key","models":{"claude-proxy":{}}},
            "amazon_bedrock":{"models":{"amazon.nova-micro-v1:0":{}}}
        }
    }));
    let missing =
        provider(json!({"auth":{"method":"unloaded.plugin"}, "adapters":{"openai_responses":{}}}));
    let report = build_provider_registry_from_configs(
        &BTreeMap::from([
            ("corporate".into(), config.clone()),
            ("degraded".into(), missing),
        ]),
        None,
        &fixture.registry,
        fixture.vault.clone(),
        fixture.env.clone(),
    );
    assert_eq!(report.degraded.len(), 1);
    assert!(
        matches!(&report.degraded["degraded"], ProviderError::Config(message) if message.contains("unloaded.plugin"))
    );
    assert!(report.registry.get("degraded").is_none());
    let adapter = report.registry.get("corporate").unwrap();
    let mut openai = request("gpt-proxy");
    openai.max_output_tokens = Some(67);
    adapter.complete(openai).await.unwrap();
    adapter.complete(request("claude-proxy")).await.unwrap();
    adapter
        .complete(request("amazon.nova-micro-v1:0"))
        .await
        .unwrap();
    let discovery = report.registry.discover_models("corporate").await.unwrap();
    assert!(discovery.complete);
    for id in [
        "openai_responses-vault-token",
        "anthropic-vault-token",
        "amazon_bedrock-vault-token",
    ] {
        assert!(
            discovery
                .models
                .iter()
                .any(|entry| entry.model.id.as_ref() == id),
            "{id}"
        );
    }
    assert_eq!(method.resolves.load(Ordering::Relaxed), 1);
    assert_eq!(method.signatures.load(Ordering::Relaxed), 3);
    assert_eq!(method.discovery.load(Ordering::Relaxed), 3);

    let requests = http.await.unwrap();
    assert_eq!(
        requests[0].target,
        "/corporate/v7/responses?tenant=billing+%26+support"
    );
    assert_eq!(
        requests[1].target,
        "/messages/v3/messages?tenant=billing+%26+support"
    );
    let openai: Value = serde_json::from_slice(&requests[0].body).unwrap();
    assert_eq!(openai["instructions"], "");
    assert_eq!(openai["max_tokens"], 67);
    for stripped in ["store", "parallel_tool_calls", "max_output_tokens"] {
        assert!(openai.get(stripped).is_none(), "{stripped}");
    }
    assert_eq!(requests[1].headers["openai-intent"], "conversation-edits");
    assert!(
        requests[2]
            .target
            .starts_with("/model/amazon.nova-micro-v1")
    );
    assert!(
        requests[2]
            .target
            .ends_with("/converse?tenant=billing+%26+support")
    );
    for request in &requests[..2] {
        assert_eq!(request.headers["x-session-initiator"], "user");
    }
    for request in &requests {
        assert_eq!(request.method, "POST");
        assert_eq!(request.headers["x-corp-token"], "vault-token");
        assert_eq!(
            request.headers["authorization"],
            "Bearer explicit-plugin-token"
        );
        assert_eq!(request.headers["x-corporate-default"], "method-default");
        assert_eq!(request.headers["x-override"], "provider-value");
        assert_eq!(
            request.headers["x-corp-body-hash"],
            hex::encode(Sha256::digest(&request.body))
        );
        for unwanted in ["x-remove-before-send", "x-configured-key", "x-other-key"] {
            assert!(!request.headers.contains_key(unwanted), "{unwanted}");
        }
    }

    let tool = resolve_provider_tool_connection(
        "corporate",
        &config,
        "claude",
        Some("anthropic"),
        "claude-proxy",
        &fixture.registry,
        fixture.vault.clone(),
    )
    .await
    .unwrap();
    assert_eq!(
        tool.base_url,
        format!("{base}/messages/v3?tenant=billing+%26+support")
    );
    assert_eq!(tool.headers["X-Corp-Token"], "vault-token");
    assert_eq!(
        tool.headers["Authorization"],
        "Bearer explicit-plugin-token"
    );
    assert_eq!(tool.receipt_key, "corporate-account");
    assert!(tool.signing_credential.is_some());
}

#[tokio::test]
async fn draft_discovery_can_use_a_staged_plugin_credential() {
    let mut fixture = TestAuth::new();
    let method = Arc::new(CorporateAuth::new("http://127.0.0.1:7777/preview".into()));
    fixture.registry.register(method.clone()).unwrap();
    let staged = fixture
        .vault
        .create_staged(
            method.descriptor.id.clone(),
            method.descriptor.owner_plugin.clone(),
            summary("Corporate"),
            "corporate-account".into(),
            json!({"token":"staged"}),
            60_000,
        )
        .unwrap();
    let request: DraftProviderModelListingRequest = serde_json::from_value(json!({
        "provider_id": "draft",
        "endpoint": {},
        "auth": {"method":"corporate.sso", "credential_id":staged.id},
        "network": {},
        "adapter_ids": ["openai_responses"],
        "adapters": {},
    }))
    .unwrap();
    let target =
        draft_provider_adapter_models_target(&request, &fixture.registry, fixture.vault.clone())
            .unwrap();
    let listing = list_provider_adapter_models(
        &target,
        None,
        client(),
        fixture.vault.clone(),
        fixture.env.clone(),
    )
    .await;
    assert!(
        listing.adapters[0].failure.is_none(),
        "{:?}",
        listing.adapters[0].failure
    );
    assert_eq!(
        listing.adapters[0].models[0].id.as_ref(),
        "openai_responses-staged"
    );
    assert_eq!(
        listing.adapters[0].resolved_base_url.as_deref(),
        Some("http://127.0.0.1:7777/preview/corporate/v7")
    );
    assert!(matches!(
        managed_provider_credential("draft", &target.config, &fixture.registry, fixture.vault.clone()),
        Err(ProviderError::Config(message)) if message.contains("staged")
    ));
}

#[tokio::test]
async fn copilot_configures_an_anthropic_only_provider_and_resolves_enterprise_origin() {
    let (base, http) = peer(vec![
        ("200 OK", json!({
            "data":[{"id":"claude-proxy","supported_endpoints":["/v1/messages"]},
            {"id":"gpt-filtered","supported_endpoints":["/chat/completions"]}]
        })),
        ("200 OK", json!({"model":"claude-proxy","stop_reason":"end_turn","content":[{"type":"text","text":"ok"}]})),
    ]).await;
    let fixture = TestAuth::new();
    let id = AuthMethodId::builtin_github_copilot();
    let saved = fixture
        .vault
        .create_active(
            id.clone(),
            None,
            summary("Copilot"),
            "copilot-public".into(),
            json!({"access_token":"copilot-token"}),
        )
        .unwrap();
    let mut config = provider(json!({
        "endpoint":{"base_url":base},
        "auth":{"method":id, "credential_id":saved.id},
        "adapters":{"anthropic":{"models":{"claude-proxy":{}}}}
    }));
    let build = build_provider_registry_from_configs(
        &BTreeMap::from([("copilot".into(), config.clone())]),
        None,
        &fixture.registry,
        fixture.vault.clone(),
        fixture.env.clone(),
    );
    assert!(build.degraded.is_empty(), "{:?}", build.degraded);
    let discovery = build.registry.discover_models("copilot").await.unwrap();
    assert_eq!(discovery.models.len(), 1);
    assert_eq!(discovery.models[0].model.id.as_ref(), "claude-proxy");
    build
        .registry
        .get("copilot")
        .unwrap()
        .complete(request("claude-proxy"))
        .await
        .unwrap();
    let requests = http.await.unwrap();
    assert_eq!(requests[0].target, "/models");
    assert_eq!(requests[1].target, "/v1/messages");
    for request in &requests {
        assert_eq!(request.headers["authorization"], "Bearer copilot-token");
        assert!(!request.headers.contains_key("x-api-key"));
    }
    assert_eq!(requests[1].headers["x-initiator"], "user");

    let enterprise = fixture
        .vault
        .create_active(
            id,
            None,
            summary("Copilot Enterprise"),
            "copilot-enterprise".into(),
            json!({"access_token":"enterprise-token", "enterprise_domain":"github.example.test"}),
        )
        .unwrap();
    config.auth.credential_id = Some(enterprise.id);
    config.endpoint.base_url = None;
    let binding =
        managed_provider_credential("copilot", &config, &fixture.registry, fixture.vault.clone())
            .unwrap();
    let auth = binding
        .resolve_auth(false, AuthResolveReason::Initial)
        .await
        .unwrap();
    assert_eq!(
        auth.endpoint_override.as_deref(),
        Some("https://copilot-api.github.example.test/")
    );
    assert_eq!(auth.headers["authorization"], "Bearer enterprise-token");
}
