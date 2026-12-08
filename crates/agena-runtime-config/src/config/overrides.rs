//! Runtime-private adapter that materializes Runtime-owned parsed overrides into the
//! raw configuration schema.

use super::{RawConfig, RawTracingConfig, RawUiConfig};
use crate::ConfigOverride;
use crate::config_override::ProviderProtocolPath;
use agena_provider::AuthMethodId;

/// Applies a single parsed CLI `--set` override to a mutable `RawConfig`.
pub fn apply_config_override(override_value: &ConfigOverride, config: &mut RawConfig) {
    match override_value {
        ConfigOverride::TracingFilter(filter) => {
            config
                .tracing
                .get_or_insert_with(RawTracingConfig::default)
                .filter = Some(filter.clone());
        }
        ConfigOverride::TracingDatabase(level) => {
            config
                .tracing
                .get_or_insert_with(RawTracingConfig::default)
                .database = Some(level.clone());
        }
        ConfigOverride::TracingAdapter(mode) => {
            config
                .tracing
                .get_or_insert_with(RawTracingConfig::default)
                .adapter = Some(mode.clone());
        }
        ConfigOverride::UiLocale(locale) => {
            config.ui.get_or_insert_with(RawUiConfig::default).locale = Some(locale.clone());
        }
        ConfigOverride::UiPreference { path, value } => {
            if let Some((key, nested)) = path.split_first() {
                let preferences = &mut config
                    .ui
                    .get_or_insert_with(RawUiConfig::default)
                    .preferences;
                let mut entry = preferences
                    .entry(key.clone())
                    .or_insert(serde_json::Value::Null);
                for key in nested {
                    if !entry.is_object() {
                        *entry = serde_json::json!({});
                    }
                    entry = entry
                        .as_object_mut()
                        .expect("object above")
                        .entry(key)
                        .or_insert(serde_json::Value::Null);
                }
                *entry = value.clone();
            }
        }
        ConfigOverride::ProviderRequestTimeoutSecs { provider_id, value } => {
            config
                .providers
                .providers
                .entry(provider_id.clone())
                .or_default()
                .network
                .request_timeout_secs = Some(*value);
        }
        ConfigOverride::ProviderConnectTimeoutSecs { provider_id, value } => {
            config
                .providers
                .providers
                .entry(provider_id.clone())
                .or_default()
                .network
                .connect_timeout_secs = Some(*value);
        }
        ConfigOverride::ProviderEndpointBaseUrl { provider_id, value } => {
            config
                .providers
                .providers
                .entry(provider_id.clone())
                .or_default()
                .endpoint
                .base_url = Some(value.clone());
        }
        ConfigOverride::ProviderEndpointProtocolPath {
            provider_id,
            protocol,
            value,
        } => {
            let paths = &mut config
                .providers
                .providers
                .entry(provider_id.clone())
                .or_default()
                .endpoint
                .protocol_paths;
            let path = match protocol {
                ProviderProtocolPath::OpenAi => &mut paths.openai,
                ProviderProtocolPath::Anthropic => &mut paths.anthropic,
                ProviderProtocolPath::Gemini => &mut paths.gemini,
            };
            *path = Some(value.clone());
        }
        ConfigOverride::ProviderAuthMethod { provider_id, value } => {
            config
                .providers
                .providers
                .entry(provider_id.clone())
                .or_default()
                .auth
                .method = Some(value.clone());
        }
        ConfigOverride::ProviderAuthCredentialId { provider_id, value } => {
            config
                .providers
                .providers
                .entry(provider_id.clone())
                .or_default()
                .auth
                .credential_id = Some(value.clone());
        }
        ConfigOverride::ProviderAuthApiKey {
            provider_id,
            setting,
        } => {
            let auth = &mut config
                .providers
                .providers
                .entry(provider_id.clone())
                .or_default()
                .auth;
            auth.method.get_or_insert_with(AuthMethodId::core_api_key);
            // The shorthand replaces any earlier API-key source.
            auth.config.remove("env_var");
            auth.config.remove("inline_api_key");
            auth.config
                .insert(setting.key.clone(), setting.value.clone());
        }
        ConfigOverride::ProviderAuthConfigEntry {
            provider_id,
            setting,
        } => {
            config
                .providers
                .providers
                .entry(provider_id.clone())
                .or_default()
                .auth
                .config
                .insert(setting.key.clone(), setting.value.clone());
        }
        ConfigOverride::ProviderEnabled { provider_id, value } => {
            config
                .providers
                .providers
                .entry(provider_id.clone())
                .or_default()
                .enabled = Some(*value);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parses_and_applies_provider_overrides() {
        let mut raw = serde_json::from_value::<RawConfig>(json!({
            "providers": {"relay": {"adapters": {"ollama": {"enabled": true}}}}
        }))
        .unwrap();
        for expression in [
            "providers.relay.endpoint.base_url=https://relay.example.test/v1/",
            "providers.relay.endpoint.protocol_paths.openai=/api/v3",
            "providers.relay.endpoint.protocol_paths.anthropic=/messages/",
            "providers.relay.endpoint.protocol_paths.gemini=/generative",
            "providers.relay.auth.api_key=env:RELAY_API_KEY",
        ] {
            apply_config_override(&expression.parse().unwrap(), &mut raw);
        }
        let provider = &raw.clone().resolve().unwrap().providers["relay"];
        assert_eq!(provider.auth.method, AuthMethodId::core_api_key());
        assert_eq!(provider.auth.config_str("env_var"), Some("RELAY_API_KEY"));
        assert_eq!(
            provider.endpoint.base_url.as_deref(),
            Some("https://relay.example.test/v1")
        );
        assert_eq!(provider.endpoint.protocol_paths.openai, "/api/v3");
        assert_eq!(provider.endpoint.protocol_paths.anthropic, "/messages");
        assert_eq!(provider.endpoint.protocol_paths.gemini, "/generative");

        for expression in [
            "providers.relay.auth.method=acme.corp_sso",
            "providers.relay.auth.credential_id=cred_example:1",
            "providers.relay.auth.config.region=eu-west-3",
            r#"providers.relay.auth.config.claims={"extra":true}"#,
        ] {
            apply_config_override(&expression.parse().unwrap(), &mut raw);
        }
        for (source, expected) in [("inline:secret=1", "secret=1"), ("secret=2", "secret=2")] {
            let expression = format!("providers.relay.auth.api_key={source}");
            let setting: ConfigOverride = expression.parse().unwrap();
            assert!(!format!("{setting:?}").contains("secret="));
            apply_config_override(&setting, &mut raw);
            let config = &raw.providers.providers["relay"].auth.config;
            assert_eq!(config["inline_api_key"], expected);
        }
        let provider = &raw.resolve().unwrap().providers["relay"];
        assert_eq!(provider.auth.method.as_ref(), "acme.corp_sso");
        assert_eq!(
            provider.auth.credential_id.as_ref().unwrap().as_ref(),
            "cred_example:1"
        );
        assert_eq!(provider.auth.config_str("region"), Some("eu-west-3"));
        assert_eq!(provider.auth.config["claims"], json!({"extra": true}));
        assert_eq!(provider.auth.config_str("env_var"), None);
        assert_eq!(provider.auth.config_str("inline_api_key"), Some("secret=2"));
    }

    #[test]
    fn rejects_retired_provider_overrides_and_invalid_ids() {
        for field in [
            "mode",
            "subtype",
            "issuer",
            "access",
            "base_url",
            "protocol_paths.openai",
        ] {
            let key = format!("providers.relay.auth.{field}");
            let error = format!("{key}=anything")
                .parse::<ConfigOverride>()
                .unwrap_err();
            assert_eq!(
                error,
                crate::RuntimeConfigOverrideError::InvalidOverride(key)
            );
        }
        for (override_expression, expected) in [
            ("providers.relay.auth.method=unnamespaced", "auth method ID"),
            (
                "providers.relay.auth.credential_id=id/invalid",
                "credential ID",
            ),
        ] {
            let error = override_expression.parse::<ConfigOverride>().unwrap_err();
            assert!(
                matches!(error, crate::RuntimeConfigOverrideError::Validation(message) if message.contains(expected))
            );
        }
    }
}
