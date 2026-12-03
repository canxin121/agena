use super::*;
use agena_domain::AGENA_USER_AGENT;
use agena_provider::{AuthMethodId, ProviderModelDiscoveryConfig, ProviderProtocolPathsConfig};
use agena_runtime_config::{ProviderAdapterDefinition, ProviderKind, ResolvedProviderConfig};
use serde_json::json;

use crate::test_support::{TestAuth, TestEnv, client, provider};

fn fixture() -> TestAuth {
    TestAuth::with_env(TestEnv(
        [("TOOL_KEY".into(), "test-gateway-key".into())].into(),
    ))
}

fn gateway() -> ResolvedProviderConfig {
    provider(json!({
        "endpoint": {
            "base_url": "http://127.0.0.1:8317/gateway",
            "protocol_paths": {
                "openai": "/responses-api/v1",
                "anthropic": "/messages-api/v1",
                "gemini": "/google-api/v1beta"
            }
        },
        "auth": {"method": "core.api_key", "config": {"env_var": "TOOL_KEY"}}
    }))
}

#[tokio::test]
async fn tool_protocol_uses_current_provider_paths_and_key_without_a_chat_adapter() {
    let config = gateway();
    let fixture = fixture();
    for (protocol, path, header, value) in [
        (
            "chatgpt",
            "responses-api/v1",
            "authorization",
            "Bearer test-gateway-key",
        ),
        ("claude", "messages-api/v1", "x-api-key", "test-gateway-key"),
        (
            "gemini",
            "google-api/v1beta",
            "x-goog-api-key",
            "test-gateway-key",
        ),
    ] {
        let connection = resolve_provider_tool_connection(
            "gateway",
            &config,
            protocol,
            None,
            "chat-model",
            &fixture.registry,
            fixture.vault.clone(),
        )
        .await
        .unwrap();
        assert_eq!(
            connection.base_url,
            format!("http://127.0.0.1:8317/gateway/{path}")
        );
        assert_eq!(connection.headers[header], value);
        assert_eq!(connection.headers["user-agent"], AGENA_USER_AGENT);
        assert_eq!(connection.model.as_deref(), Some("chat-model"));
    }
}

#[tokio::test]
async fn selected_provider_adapter_controls_headers_and_preserves_the_session_model() {
    let mut config = provider(json!({
        "endpoint": {"base_url":"http://127.0.0.1:8317/gateway"},
        "auth": {"method":"core.api_key","config":{"env_var":"TOOL_KEY"}},
        "adapters": {"openai_responses":{
            "user_agent":"gateway-client",
            "auth_header":"X-Gateway-Token",
            "auth_scheme":"Token",
            "extra_headers":{"X-Tenant":"tenant-a","USER-AGENT":"overridden-client-a","User-Agent":"overridden-client-b"},
            "models":{"other-configured-model":{}}
        }}
    }));
    let fixture = fixture();
    let connection = resolve_provider_tool_connection(
        "gateway",
        &config,
        "chatgpt",
        Some("openai_responses"),
        "team/model-alias",
        &fixture.registry,
        fixture.vault.clone(),
    )
    .await
    .unwrap();
    assert_eq!(connection.model.as_deref(), Some("team/model-alias"));
    assert_eq!(
        connection.headers["x-gateway-token"],
        "Token test-gateway-key"
    );
    assert_eq!(connection.headers["x-tenant"], "tenant-a");
    assert_eq!(connection.headers["user-agent"], "gateway-client");
    assert!(!connection.headers.contains_key("authorization"));
    assert_eq!(
        connection
            .headers
            .keys()
            .filter(|name| name.eq_ignore_ascii_case("user-agent"))
            .count(),
        1
    );

    let ProviderAdapterDefinition::OpenAiResponses(adapter) = &mut config
        .adapters
        .get_mut(&ProviderKind::OpenAiResponses)
        .unwrap()
        .definition
    else {
        unreachable!()
    };
    adapter.user_agent = None;
    adapter
        .extra_headers
        .retain(|name, _| !name.eq_ignore_ascii_case("user-agent"));
    for protocol in ["chatgpt", "claude", "gemini"] {
        let connection = resolve_provider_tool_connection(
            "gateway",
            &config,
            protocol,
            Some("ollama"),
            "current-session-model",
            &fixture.registry,
            fixture.vault.clone(),
        )
        .await
        .unwrap();
        assert_eq!(connection.model.as_deref(), Some("current-session-model"));
        assert_eq!(connection.headers["user-agent"], AGENA_USER_AGENT);
    }
}

#[tokio::test]
async fn missing_provider_endpoint_never_falls_back_to_a_vendor() {
    let mut config = gateway();
    config.endpoint.base_url = None;
    config.auth.method = AuthMethodId::core_none();
    config.auth.config.clear();
    let fixture = fixture();
    let result = resolve_provider_tool_connection(
        "gateway",
        &config,
        "chatgpt",
        None,
        "model",
        &fixture.registry,
        fixture.vault.clone(),
    )
    .await;
    assert!(
        matches!(result, Err(crate::ProviderError::Config(message)) if message.contains("no tool endpoint"))
    );
}

#[test]
fn gateway_sdk_url_replaces_the_existing_protocol_suffix_and_preserves_query() {
    let mut config = gateway();
    config.endpoint.protocol_paths = ProviderProtocolPathsConfig::default();
    config.endpoint.base_url =
        Some("https://gateway.example/custom/v1/?tenant=relay%2Ftest".into());
    for (kind, expected) in [
        (
            ProviderKind::OpenAiChatCompletions,
            "https://gateway.example/custom/v1?tenant=relay%2Ftest",
        ),
        (
            ProviderKind::Anthropic,
            "https://gateway.example/custom/v1?tenant=relay%2Ftest",
        ),
        (
            ProviderKind::Gemini,
            "https://gateway.example/custom/v1beta?tenant=relay%2Ftest",
        ),
    ] {
        assert_eq!(
            auth_resolution::tool_protocol_base(kind, &config, &Default::default(), None).unwrap(),
            expected
        );
    }
    assert_eq!(
        auth_resolution::adapter_base(
            ProviderKind::OpenAiChatCompletions,
            &config,
            &Default::default(),
            None,
        )
        .unwrap(),
        "https://gateway.example/custom/v1?tenant=relay%2Ftest"
    );
}

#[test]
fn model_discovery_targets_include_configured_models_urls_and_skip_configured_only() {
    let fixture = fixture();
    let mut config = provider(json!({
        "endpoint":{"base_url":"http://127.0.0.1:8317/gateway"},
        "auth":{"method":"core.api_key","config":{"env_var":"TOOL_KEY"}},
        "adapters":{"openai_responses":{"models_url":"https://catalog.example/models"}}
    }));
    let targets = provider_model_discovery_targets(
        "gateway",
        &config,
        &fixture.registry,
        fixture.vault.clone(),
        None,
    )
    .unwrap();
    assert!(
        targets
            .iter()
            .any(|url| url == "https://catalog.example/models")
    );
    assert!(
        targets
            .iter()
            .any(|url| url.starts_with("http://127.0.0.1:8317/"))
    );
    config
        .adapters
        .get_mut(&ProviderKind::OpenAiResponses)
        .unwrap()
        .model_discovery = ProviderModelDiscoveryConfig::ConfiguredOnly;
    assert!(
        provider_model_discovery_targets(
            "gateway",
            &config,
            &fixture.registry,
            fixture.vault.clone(),
            None
        )
        .unwrap()
        .is_empty()
    );
}

#[tokio::test]
async fn saved_configured_only_probe_returns_local_models_without_resolving_a_key() {
    let config = provider(json!({
        "endpoint":{"base_url":"https://unused.example"},
        "auth":{"method":"core.api_key","config":{"env_var":"UNSET"}},
        "adapters":{"openai_responses":{
            "model_discovery":"configured_only",
            "models":{"configured-model":{}}
        }}
    }));
    let fixture = fixture();
    let target = saved_provider_adapter_models_target(
        "gateway",
        &config,
        &["openai_responses".into()],
        &fixture.registry,
        fixture.vault.clone(),
    )
    .unwrap();
    let probes = list_provider_adapter_models(
        &target,
        None,
        client(),
        fixture.vault.clone(),
        fixture.env.clone(),
    )
    .await;
    assert!(probes.adapters[0].failure.is_none());
    assert_eq!(probes.adapters[0].models.len(), 1);
    assert_eq!(probes.adapters[0].models[0].id.as_ref(), "configured-model");
}
