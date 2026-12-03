use agena_provider::AuthMethodId;
use agena_runtime_config::{ConfigError, ProviderAdapterDefinition, ProviderKind, RawConfig};
use serde_json::{Value, json};

fn gemini_interactions(adapter: Value) -> Value {
    json!({"providers": {"gemini": {
        "endpoint": {"base_url": "https://generativelanguage.googleapis.com/v1beta"},
        "auth": {"method": "core.api_key", "config": {"env_var": "GEMINI_API_KEY"}},
        "adapters": {"gemini_interactions": adapter}
    }}})
}

#[test]
fn resolves_standard_api_key_with_gemini_interactions_adapter() {
    let raw: RawConfig = serde_json::from_value(gemini_interactions(json!({
        "enabled": true,
        "auth_header": "x-goog-api-key"
    })))
    .unwrap();

    let resolved = raw.resolve().unwrap();
    let provider = &resolved.providers["gemini"];
    assert_eq!(provider.auth.method, AuthMethodId::core_api_key());
    assert_eq!(provider.auth.config_str("env_var"), Some("GEMINI_API_KEY"));
    assert_eq!(
        provider.endpoint.base_url.as_deref(),
        Some("https://generativelanguage.googleapis.com")
    );
    assert_eq!(provider.endpoint.protocol_paths.gemini, "/v1beta");
    let adapter = &provider.adapters[&ProviderKind::GeminiInteractions];
    assert!(adapter.enabled);
    let ProviderAdapterDefinition::GeminiInteractions(http) = &adapter.definition else {
        panic!("unexpected adapter definition: {:?}", adapter.definition);
    };
    assert_eq!(http.options.auth_header.as_deref(), Some("x-goog-api-key"));
    assert!(http.options.auth_scheme.is_none());
}

#[test]
fn rejects_an_invalid_gemini_interactions_endpoint() {
    let mut config = gemini_interactions(json!({"enabled": true}));
    config["providers"]["gemini"]["endpoint"]["base_url"] = json!("ftp://example.test/v1beta");
    let raw: RawConfig = serde_json::from_value(config).unwrap();
    let ConfigError::InvalidProviderConfig {
        provider_id,
        message,
    } = raw.resolve().unwrap_err()
    else {
        panic!("expected an invalid-provider configuration error");
    };
    assert_eq!(provider_id, "gemini");
    assert!(message.contains("endpoint.base_url"), "{message}");
}

#[test]
fn rejects_adapter_level_base_url_and_live_ws_fields_on_gemini_interactions() {
    for (adapter, expected) in [
        (
            json!({"enabled": true, "base_url": "https://example.test/v1beta"}),
            "does not support `base_url`",
        ),
        (
            json!({"enabled": true, "realtime_ws_url": "wss://example.test/ws"}),
            "WebSocket",
        ),
    ] {
        let raw: RawConfig = serde_json::from_value(gemini_interactions(adapter)).unwrap();
        let ConfigError::InvalidProviderConfig {
            provider_id,
            message,
        } = raw.resolve().unwrap_err()
        else {
            panic!("expected an invalid-provider configuration error");
        };
        assert_eq!(provider_id, "gemini");
        assert!(message.contains(expected), "{message}");
    }
}

#[test]
fn resolves_plugin_auth_without_a_static_gemini_interactions_endpoint() {
    let raw: RawConfig = serde_json::from_value(json!({"providers": {"gemini": {
        "auth": {"method": "acme.corp_sso", "credential_id": "cred_gemini"},
        "adapters": {"gemini_interactions": {"enabled": true}}
    }}}))
    .unwrap();
    let config = raw.resolve().unwrap();
    let provider = &config.providers["gemini"];
    assert_eq!(provider.auth.method.as_ref(), "acme.corp_sso");
    assert_eq!(
        provider.auth.credential_id.as_ref().unwrap().as_ref(),
        "cred_gemini"
    );
    assert_eq!(provider.endpoint.base_url, None);
    assert!(provider.adapters[&ProviderKind::GeminiInteractions].enabled);
}
