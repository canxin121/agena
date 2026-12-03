use std::str::FromStr;

use super::{BTreeMap, Merge, merge_map, normalize_optional, validate_configured_models};
use crate::{
    ConfigError, HttpProviderAdapterConfig, ProviderAdapterDefinition, ProviderKind,
    ResolvedProviderAdapterConfig, ResolvedProviderAuthConfig, ResolvedProviderConfig,
};
use agena_provider::{
    AdapterDialectPatch, AuthMethodId, ProviderAdapterOverlay, ProviderEndpointConfig,
    ProviderEndpointOverlay, ProviderNetworkConfig, ProviderOverlay, ProviderProtocolPathsConfig,
    ResolvedProviderModelConfig, StreamTransportMode, is_valid_user_agent,
};
use http::{HeaderName, HeaderValue};
use url::{Position, Url};

pub(super) trait ProviderOverlayExt {
    fn merge_project_from(&mut self, overlay: Self);

    fn resolve(self, provider_id: String) -> Result<(String, ResolvedProviderConfig), ConfigError>;
}

impl ProviderOverlayExt for ProviderOverlay {
    fn merge_project_from(&mut self, mut overlay: Self) {
        // Workspace adapters compose field by field for each declared kind.
        let adapters = std::mem::take(&mut overlay.adapters);
        self.merge_from(overlay);
        merge_map(&mut self.adapters, adapters);
    }

    fn resolve(self, provider_id: String) -> Result<(String, ResolvedProviderConfig), ConfigError> {
        let enabled = self.enabled.unwrap_or(true);
        if self.adapters.is_empty() {
            return Err(ConfigError::InvalidProviderConfig {
                provider_id,
                message: "provider must declare at least one adapter under `providers.<id>.adapters.<kind>`".to_owned(),
            });
        }

        let mut adapters = BTreeMap::new();
        let mut models = BTreeMap::new();
        for (adapter_id, mut adapter_raw) in self.adapters {
            let kind = ProviderKind::from_str(&adapter_id)
                .map_err(|error| invalid_provider(&provider_id, error.to_string()))?;
            let adapter_id = adapter_id.trim();
            normalize_model_configs(&mut adapter_raw.models);
            validate_configured_models(
                &provider_id,
                &format!("adapter `{adapter_id}`"),
                &adapter_raw.models,
            )?;
            let adapter = resolve_adapter(&provider_id, adapter_id, kind, adapter_raw)?;
            if adapters.insert(kind, adapter.config).is_some() {
                return Err(invalid_provider(
                    &provider_id,
                    format!("duplicate adapter `{adapter_id}` after normalization"),
                ));
            }
            models.extend(
                adapter
                    .models
                    .into_iter()
                    .map(|(model_id, model)| ((adapter_id.to_owned(), model_id), model)),
            );
        }

        let endpoint = resolve_endpoint(&provider_id, self.endpoint)?;
        let auth = ResolvedProviderAuthConfig {
            method: self.auth.method.unwrap_or_else(|| {
                if adapters.keys().all(|kind| *kind == ProviderKind::Ollama) {
                    AuthMethodId::core_none()
                } else {
                    AuthMethodId::core_api_key()
                }
            }),
            credential_id: self.auth.credential_id,
            config: self.auth.config,
        };
        let dialect = self
            .dialect
            .map(|dialect| normalize_dialect(&provider_id, dialect))
            .transpose()?
            .filter(|dialect| !dialect.is_empty());
        let defaults = ProviderNetworkConfig::default();
        let network = ProviderNetworkConfig {
            request_timeout_secs: self
                .network
                .request_timeout_secs
                .unwrap_or(defaults.request_timeout_secs),
            connect_timeout_secs: self
                .network
                .connect_timeout_secs
                .unwrap_or(defaults.connect_timeout_secs),
        };
        if network.request_timeout_secs == 0 || network.connect_timeout_secs == 0 {
            return Err(ConfigError::InvalidProviderConfig {
                provider_id: provider_id.clone(),
                message: "network timeout values must be greater than zero".to_owned(),
            });
        }
        Ok((
            provider_id,
            ResolvedProviderConfig {
                enabled,
                endpoint,
                auth,
                dialect,
                network,
                adapters,
                models,
            },
        ))
    }
}

#[derive(Debug, Clone)]
struct ResolvedAdapterWithModels {
    config: ResolvedProviderAdapterConfig,
    models: BTreeMap<String, ResolvedProviderModelConfig>,
}

fn normalize_model_configs(models: &mut BTreeMap<String, ResolvedProviderModelConfig>) {
    for configured in models.values_mut() {
        configured.definition.capabilities.normalize_compact_patch();
    }
}

fn normalized_configured_model_id(adapter_id: &str, model_id: String) -> String {
    if adapter_id == "anthropic" {
        agena_provider::normalize_anthropic_model_id(model_id.as_str())
    } else {
        model_id
    }
}

fn resolve_adapter(
    provider_id: &str,
    adapter_id: &str,
    kind: ProviderKind,
    mut raw: ProviderAdapterOverlay,
) -> Result<ResolvedAdapterWithModels, ConfigError> {
    let raw_models = std::mem::take(&mut raw.models);
    let config = resolve_adapter_config(provider_id, adapter_id, kind, raw)?;
    let mut models = BTreeMap::new();
    for (model_id, configured) in raw_models {
        let model_id = normalized_configured_model_id(adapter_id, model_id);
        if models.insert(model_id.clone(), configured).is_some() {
            return Err(ConfigError::InvalidProviderConfig {
                provider_id: provider_id.to_owned(),
                message: format!(
                    "adapter `{adapter_id}` contains duplicate model id after normalization: `{model_id}`"
                ),
            });
        }
    }
    Ok(ResolvedAdapterWithModels { config, models })
}

fn resolve_adapter_config(
    provider_id: &str,
    adapter_id: &str,
    kind: ProviderKind,
    raw: ProviderAdapterOverlay,
) -> Result<ResolvedProviderAdapterConfig, ConfigError> {
    let ProviderAdapterOverlay {
        backend,
        enabled,
        model_discovery,
        base_url,
        models_url,
        capability_family,
        messages_url,
        auth_header,
        auth_scheme,
        user_agent,
        extra_beta_header,
        eager_input_streaming,
        extra_headers,
        stream_mode,
        realtime_ws_url,
        instance_url,
        ai_gateway_url,
        ai_gateway_headers,
        feature_flags,
        models: _,
    } = raw;
    let base_url = normalize_optional(base_url);
    let auth_header = normalize_optional(auth_header);
    let auth_scheme = normalize_optional(auth_scheme);
    let extra_beta_header = normalize_optional(extra_beta_header);
    let scope = format!("adapter `{adapter_id}`");
    validate_header_name(
        provider_id,
        &format!("{scope} auth_header"),
        auth_header.as_deref(),
    )?;
    validate_header_map(
        provider_id,
        &format!("{scope} extra_headers"),
        &extra_headers,
    )?;
    validate_header_map(
        provider_id,
        &format!("{scope} ai_gateway_headers"),
        &ai_gateway_headers,
    )?;
    for (field, value) in [
        ("auth_scheme", auth_scheme.as_deref()),
        ("extra_beta_header", extra_beta_header.as_deref()),
    ] {
        if value.is_some_and(|value| HeaderValue::from_str(value).is_err()) {
            return Err(invalid_provider(
                provider_id,
                format!("{scope} {field} must be a valid HTTP header value"),
            ));
        }
    }
    let user_agent = normalize_optional(user_agent);
    if user_agent
        .as_deref()
        .is_some_and(|value| !is_valid_user_agent(value))
    {
        return Err(ConfigError::InvalidProviderConfig {
            provider_id: provider_id.to_owned(),
            message: format!(
                "adapter `{adapter_id}` has an invalid HTTP `user_agent` header value"
            ),
        });
    }
    let definition = match kind {
        ProviderKind::Ollama => {
            ProviderAdapterDefinition::Ollama(crate::OllamaProviderOptions { base_url })
        }
        ProviderKind::OpenAiResponses => {
            let backend = backend.unwrap_or_default();
            if base_url.is_some() {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message:
                        "openai_responses adapter does not support `base_url`; use `endpoint.base_url` on the provider"
                            .to_owned(),
                });
            }
            if stream_mode.is_some() || normalize_optional(realtime_ws_url.clone()).is_some() {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message:
                        "openai_responses adapter does not accept Gemini streaming transport fields"
                            .to_owned(),
                });
            }
            ProviderAdapterDefinition::OpenAiResponses(HttpProviderAdapterConfig {
                user_agent,
                extra_headers,
                options: crate::OpenAiResponsesProviderOptions {
                    backend,
                    models_url: normalize_optional(models_url),
                    auth_header: auth_header.unwrap_or_else(|| "authorization".to_owned()),
                    auth_scheme: auth_scheme.or_else(|| Some("Bearer".to_owned())),
                    capability_family,
                },
            })
        }
        ProviderKind::OpenAiChatCompletions => {
            if backend.is_some() {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message: "openai_chat_completions adapter does not accept a Responses backend"
                        .to_owned(),
                });
            }
            if base_url.is_some() {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message: "openai_chat_completions adapter does not support `base_url`; use `endpoint.base_url` on the provider".to_owned(),
                });
            }
            if stream_mode.is_some() || normalize_optional(realtime_ws_url.clone()).is_some() {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message:
                        "openai_chat_completions adapter does not accept Gemini streaming transport fields"
                            .to_owned(),
                });
            }
            ProviderAdapterDefinition::OpenAiChatCompletions(HttpProviderAdapterConfig {
                user_agent,
                extra_headers,
                options: crate::OpenAiChatCompletionsProviderOptions {
                    models_url: normalize_optional(models_url),
                    auth_header: auth_header.unwrap_or_else(|| "authorization".to_owned()),
                    auth_scheme: auth_scheme.or_else(|| Some("Bearer".to_owned())),
                    capability_family,
                },
            })
        }
        ProviderKind::Anthropic => {
            if base_url.is_some() {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message:
                        "anthropic adapter does not support `base_url`; use `endpoint.base_url` on the provider"
                            .to_owned(),
                });
            }
            ProviderAdapterDefinition::Anthropic(HttpProviderAdapterConfig {
                user_agent,
                extra_headers,
                options: crate::AnthropicProviderOptions {
                    models_url: normalize_optional(models_url),
                    messages_url: normalize_optional(messages_url),
                    auth_header: auth_header.unwrap_or_else(|| "x-api-key".to_owned()),
                    auth_scheme,
                    extra_beta_header,
                    eager_input_streaming,
                },
            })
        }
        ProviderKind::Gemini => {
            let stream_mode = stream_mode.unwrap_or(StreamTransportMode::Sse);
            let realtime_ws_url = normalize_optional(realtime_ws_url);
            if base_url.is_some() {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message:
                        "gemini adapter does not support `base_url`; use `endpoint.base_url` on the provider"
                            .to_owned(),
                });
            }
            ProviderAdapterDefinition::Gemini(HttpProviderAdapterConfig {
                user_agent,
                extra_headers,
                options: crate::GeminiProviderOptions {
                    auth_header: auth_header.or_else(|| Some("x-goog-api-key".to_owned())),
                    auth_scheme,
                    stream_mode,
                    realtime_ws_url,
                },
            })
        }
        ProviderKind::GeminiInteractions => {
            if base_url.is_some() {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message:
                        "gemini_interactions adapter does not support `base_url`; use `endpoint.base_url` on the provider"
                            .to_owned(),
                });
            }
            if stream_mode.is_some() || normalize_optional(realtime_ws_url).is_some() {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message:
                        "gemini_interactions adapter does not accept Gemini live WebSocket transport fields"
                            .to_owned(),
                });
            }
            ProviderAdapterDefinition::GeminiInteractions(HttpProviderAdapterConfig {
                user_agent,
                extra_headers,
                options: crate::GeminiInteractionsProviderOptions {
                    auth_header,
                    auth_scheme,
                },
            })
        }
        ProviderKind::Gitlab => ProviderAdapterDefinition::Gitlab(crate::GitlabProviderOptions {
            instance_url: normalize_optional(instance_url),
            ai_gateway_url: normalize_optional(ai_gateway_url),
            ai_gateway_headers,
            feature_flags,
        }),
        ProviderKind::AmazonBedrock => {
            ProviderAdapterDefinition::AmazonBedrock(crate::AmazonBedrockProviderOptions)
        }
    };

    Ok(ResolvedProviderAdapterConfig {
        enabled: enabled.unwrap_or(false),
        model_discovery: model_discovery.unwrap_or_default(),
        definition,
    })
}

fn resolve_endpoint(
    provider_id: &str,
    overlay: ProviderEndpointOverlay,
) -> Result<ProviderEndpointConfig, ConfigError> {
    let paths = overlay.protocol_paths;
    let has_explicit_paths =
        paths.openai.is_some() || paths.anthropic.is_some() || paths.gemini.is_some();
    let base_url = overlay
        .base_url
        .as_deref()
        .map(|value| {
            normalize_base_url(provider_id, "endpoint.base_url", value, !has_explicit_paths)
        })
        .transpose()?;
    let defaults = ProviderProtocolPathsConfig::default();
    let protocol_paths = normalize_protocol_paths(
        provider_id,
        "endpoint.protocol_paths",
        ProviderProtocolPathsConfig {
            openai: paths.openai.unwrap_or(defaults.openai),
            anthropic: paths.anthropic.unwrap_or(defaults.anthropic),
            gemini: paths.gemini.unwrap_or(defaults.gemini),
        },
    )?;
    Ok(ProviderEndpointConfig {
        base_url,
        protocol_paths,
    })
}

fn parse_http_url(provider_id: &str, field: &str, value: &str) -> Result<Url, ConfigError> {
    let value = value.trim();
    let authority = value.split_once("://").map(|(scheme, rest)| {
        (
            scheme,
            rest.split(['/', '?', '#']).next().unwrap_or_default(),
        )
    });
    let url = Url::parse(value).ok().filter(|url| {
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && authority.is_some_and(|(scheme, authority)| {
                scheme.eq_ignore_ascii_case(url.scheme())
                    && !authority.is_empty()
                    && !authority.contains('@')
            })
            && !value.contains('\\')
            && !value
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
    });
    url.ok_or_else(|| {
        invalid_provider(
            provider_id,
            format!("{field} must be an absolute HTTP or HTTPS URL without user info"),
        )
    })
}

fn normalize_base_url(
    provider_id: &str,
    field: &str,
    value: &str,
    strip_default_path: bool,
) -> Result<String, ConfigError> {
    let url = parse_http_url(provider_id, field, value)?;
    let path = url.path().trim_end_matches('/');
    let path = if strip_default_path && matches!(path, "/v1" | "/v1beta") {
        ""
    } else {
        path
    };
    Ok(format!(
        "{}{path}{}",
        &url[..Position::BeforePath],
        &url[Position::AfterPath..]
    ))
}

fn normalize_protocol_paths(
    provider_id: &str,
    field: &str,
    paths: ProviderProtocolPathsConfig,
) -> Result<ProviderProtocolPathsConfig, ConfigError> {
    let normalize_path = |protocol: &str, value: &str| {
        let value = value.trim();
        if value.starts_with("//")
            || value.contains("://")
            || value.contains(['?', '#', '\\'])
            || value
                .chars()
                .any(|ch| ch.is_whitespace() || ch.is_control())
        {
            return Err(invalid_provider(
                provider_id,
                format!("{field}.{protocol} must be a relative URL path"),
            ));
        }
        let path = value.trim_matches('/');
        Ok(if path.is_empty() {
            String::new()
        } else {
            format!("/{path}")
        })
    };
    Ok(ProviderProtocolPathsConfig {
        openai: normalize_path("openai", &paths.openai)?,
        anthropic: normalize_path("anthropic", &paths.anthropic)?,
        gemini: normalize_path("gemini", &paths.gemini)?,
    })
}

fn normalize_dialect(
    provider_id: &str,
    mut dialect: AdapterDialectPatch,
) -> Result<AdapterDialectPatch, ConfigError> {
    if let Some(url) = &mut dialect.default_base_url {
        *url = normalize_base_url(provider_id, "dialect.default_base_url", url, false)?;
    }
    if let Some(url) = &mut dialect.default_models_url {
        *url = parse_http_url(provider_id, "dialect.default_models_url", url)?.into();
    }
    if let Some(paths) = dialect.default_protocol_paths.take() {
        dialect.default_protocol_paths = Some(normalize_protocol_paths(
            provider_id,
            "dialect.default_protocol_paths",
            paths,
        )?);
    }
    let rules = &dialect.request_rules;
    validate_header_map(
        provider_id,
        "dialect.request_rules.static_headers",
        &rules.static_headers,
    )?;
    for (field, name) in [
        ("initiator_header", &rules.initiator_header),
        ("vision_header", &rules.vision_header),
        ("session_id_header", &rules.session_id_header),
        ("thread_id_header", &rules.thread_id_header),
    ] {
        validate_header_name(
            provider_id,
            &format!("dialect.request_rules.{field}"),
            name.as_deref(),
        )?;
    }
    Ok(dialect)
}

fn validate_header_name(
    provider_id: &str,
    field: &str,
    name: Option<&str>,
) -> Result<(), ConfigError> {
    if name.is_some_and(|name| HeaderName::from_bytes(name.as_bytes()).is_err()) {
        return Err(invalid_provider(
            provider_id,
            format!("{field} must be a valid HTTP header name"),
        ));
    }
    Ok(())
}

fn validate_header_map(
    provider_id: &str,
    field: &str,
    headers: &BTreeMap<String, String>,
) -> Result<(), ConfigError> {
    if headers.iter().any(|(name, value)| {
        HeaderName::from_bytes(name.as_bytes()).is_err() || HeaderValue::from_str(value).is_err()
    }) {
        return Err(invalid_provider(
            provider_id,
            format!("{field} must contain valid HTTP header names and values"),
        ));
    }
    Ok(())
}

fn invalid_provider(provider_id: &str, message: impl Into<String>) -> ConfigError {
    ConfigError::InvalidProviderConfig {
        provider_id: provider_id.to_owned(),
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RawConfig, resolved_config_json_value};
    use serde_json::{Value, json};

    fn resolve_provider(input: Value) -> Result<ResolvedProviderConfig, ConfigError> {
        let provider: ProviderOverlay = serde_json::from_value(input).unwrap();
        provider
            .resolve("test-provider".into())
            .map(|(_, provider)| provider)
    }

    fn resolve_adapter_definition(kind: &str, options: Value) -> Result<Value, ConfigError> {
        let resolved = resolve_provider(json!({"adapters": {(kind): options}}))?;
        let kind = kind.parse::<ProviderKind>().unwrap();
        Ok(serde_json::to_value(&resolved.adapters[&kind].definition).unwrap())
    }

    fn assert_invalid_provider_field<T: std::fmt::Debug>(
        result: Result<T, ConfigError>,
        field: &str,
    ) -> String {
        let ConfigError::InvalidProviderConfig {
            provider_id,
            message,
        } = result.unwrap_err()
        else {
            panic!("expected an invalid-provider configuration error for {field}");
        };
        assert_eq!(provider_id, "test-provider");
        assert!(message.contains(field), "{message}");
        message
    }

    #[test]
    fn project_overlay_replaces_auth_and_merges_endpoint_dialect_network_and_adapters() {
        let mut global: RawConfig = serde_json::from_value(json!({"providers": {"relay": {
            "endpoint": {
                "base_url": " https://RELAY.example.test/api/ ",
                "protocol_paths": {"openai": "/ai", "anthropic": "/messages"}
            },
            "auth": {
                "method": "core.api_key", "credential_id": "cred_global",
                "config": {"env_var": "RELAY_API_KEY"}
            },
            "dialect": {
                "default_base_url": "https://fallback.example.test/",
                "default_models_url": " https://fallback.example.test/models/ ",
                "lock_base_url": true,
                "request_rules": {"force_stream": true, "strip_fields": ["temperature"]}
            },
            "network": {"request_timeout_secs": 30},
            "adapters": {"openai_chat_completions": {
                "enabled": true, "models": {"org/model": {}}
            }}
        }}}))
        .unwrap();
        let overlay = |patch: Value| {
            serde_json::from_value::<RawConfig>(json!({"providers": {"relay": patch}})).unwrap()
        };

        global.merge_project_from_with_keys(overlay(json!({"auth": {}})), Default::default());
        let auth = &global.clone().resolve().unwrap().providers["relay"].auth;
        assert_eq!(auth.method, AuthMethodId::core_api_key());
        assert_eq!(auth.config_str("env_var"), Some("RELAY_API_KEY"));

        global.merge_project_from_with_keys(
            overlay(json!({
                "endpoint": {"protocol_paths": {"anthropic": " /v2/messages/ "}},
                "auth": {"method": "acme.corp_sso", "config": {"tenant": "workspace"}},
                "dialect": {
                    "lock_base_url": false,
                    "request_rules": {"strip_fields": ["temperature", "top_p"]}
                },
                "network": {"connect_timeout_secs": 4},
                "adapters": {"openai_chat_completions": {"user_agent": "relay/2"}}
            })),
            Default::default(),
        );
        let resolved = global.resolve().unwrap();
        let provider = &resolved.providers["relay"];
        assert_eq!(provider.auth.method.as_ref(), "acme.corp_sso");
        assert_eq!(provider.auth.credential_id, None);
        assert_eq!(
            provider.auth.config,
            BTreeMap::from([("tenant".into(), json!("workspace"))])
        );
        assert_eq!(
            provider.endpoint.base_url.as_deref(),
            Some("https://relay.example.test/api")
        );
        assert_eq!(provider.endpoint.protocol_paths.openai, "/ai");
        assert_eq!(provider.endpoint.protocol_paths.anthropic, "/v2/messages");
        assert_eq!(provider.endpoint.protocol_paths.gemini, "/v1beta");
        assert_eq!(provider.network.request_timeout_secs, 30);
        assert_eq!(provider.network.connect_timeout_secs, 4);
        let dialect = provider.dialect.as_ref().unwrap();
        assert_eq!(
            dialect.default_base_url.as_deref(),
            Some("https://fallback.example.test")
        );
        assert_eq!(
            dialect.default_models_url.as_deref(),
            Some("https://fallback.example.test/models/")
        );
        assert_eq!(dialect.lock_base_url, Some(false));
        assert_eq!(dialect.request_rules.force_stream, Some(true));
        assert_eq!(dialect.request_rules.strip_fields, ["temperature", "top_p"]);
        assert!(provider.adapters[&ProviderKind::OpenAiChatCompletions].enabled);
        assert!(
            provider
                .models
                .contains_key(&("openai_chat_completions".into(), "org/model".into()))
        );
        let wire = resolved_config_json_value(&resolved).unwrap();
        assert_eq!(
            wire["providers"]["relay"]["adapters"]["openai_chat_completions"]["user_agent"],
            "relay/2"
        );
        assert!(
            wire["providers"]["relay"]["models"]["openai_chat_completions/org/model"].is_object()
        );
    }

    #[test]
    fn auth_defaults_use_declared_adapters_and_phase_one_preserves_method_settings() {
        let cases = [
            (json!({"ollama": {}}), AuthMethodId::core_none()),
            (
                json!({"ollama": {}, "openai_responses": {}}),
                AuthMethodId::core_api_key(),
            ),
            (
                json!({"openai_responses": {"backend": "chatgpt_codex"}}),
                AuthMethodId::core_api_key(),
            ),
        ];
        for (adapters, method) in cases {
            let resolved = resolve_provider(json!({"dialect": {}, "adapters": adapters})).unwrap();
            assert_eq!(resolved.auth.method, method);
            assert!(resolved.endpoint.base_url.is_none());
            assert!(resolved.dialect.is_none());
            let wire = serde_json::to_value(resolved).unwrap();
            assert!(wire.get("dialect").is_none());
            assert_eq!(wire["auth"], json!({"method": method}));
        }
        assert_invalid_provider_field(resolve_provider(json!({})), "at least one adapter");

        let bedrock = resolve_provider(json!({
            "auth": {"method": "builtin.aws_sigv4", "config": {"region": " eu-west-3 "}},
            "adapters": {"amazon_bedrock": {"enabled": true}}
        }))
        .unwrap();
        assert_eq!(bedrock.auth.method, AuthMethodId::builtin_aws_sigv4());
        assert_eq!(bedrock.auth.config_str("region"), Some("eu-west-3"));
        assert_eq!(bedrock.endpoint.base_url, None);

        let plugin = resolve_provider(json!({
            "auth": {"method": "acme.corp_sso", "credential_id": "cred_example"},
            "adapters": {"openai_responses": {"backend": "chatgpt_codex"}}
        }))
        .unwrap();
        assert_eq!(plugin.auth.method.as_ref(), "acme.corp_sso");
        assert_eq!(plugin.auth.credential_id.unwrap().as_ref(), "cred_example");
        assert_eq!(plugin.endpoint.base_url, None);
    }

    #[test]
    fn endpoint_urls_and_protocol_paths_are_normalized_and_validated() {
        let resolve = |endpoint| {
            resolve_provider(json!({
                "endpoint": endpoint,
                "adapters": {"gemini": {"enabled": true}}
            }))
        };
        let provider =
            resolve(json!({"base_url": " https://RELAY.example.test/v1beta/ "})).unwrap();
        assert_eq!(
            provider.endpoint.base_url.as_deref(),
            Some("https://relay.example.test")
        );
        assert_eq!(
            provider.endpoint.protocol_paths,
            ProviderProtocolPathsConfig::default()
        );
        let provider = resolve(json!({
            "base_url": "https://relay.example.test/v1beta/",
            "protocol_paths": {"gemini": "/"}
        }))
        .unwrap();
        assert_eq!(
            provider.endpoint.base_url.as_deref(),
            Some("https://relay.example.test/v1beta")
        );
        assert_eq!(provider.endpoint.protocol_paths.gemini, "");

        for url in [
            " ",
            "relay.example.test",
            "ftp://relay.example.test",
            "https:///relay.example.test",
            "https://bad host.test",
            "https://@relay.example.test",
            "https://user:private-password@relay.example.test",
            "https:user:private-password@relay.example.test?next=https://other.example.test",
        ] {
            let message = assert_invalid_provider_field(
                resolve(json!({"base_url": url})),
                "endpoint.base_url",
            );
            assert!(!message.contains("private-password"));
        }
        for path in [
            "https://other.example.test/v1",
            "//other.example.test/v1",
            "/v1?query",
            "/v1#fragment",
        ] {
            assert_invalid_provider_field(
                resolve(json!({"protocol_paths": {"gemini": path}})),
                "endpoint.protocol_paths.gemini",
            );
        }
    }

    #[test]
    fn rejects_invalid_headers_and_network_timeouts() {
        for (options, field) in [
            (json!({"auth_header": "invalid name"}), "auth_header"),
            (
                json!({"extra_headers": {"X-Test": "value\r\ninvalid"}}),
                "extra_headers",
            ),
        ] {
            let message = assert_invalid_provider_field(
                resolve_adapter_definition("openai_responses", options),
                field,
            );
            assert!(message.contains("openai_responses"));
        }
        assert_invalid_provider_field(
            resolve_provider(json!({
                "network": {"connect_timeout_secs": 0},
                "adapters": {"ollama": {}}
            })),
            "network timeout",
        );
    }

    #[test]
    fn user_agent_is_trimmed_and_rejects_invalid_header_bytes() {
        for kind in [
            "openai_responses",
            "openai_chat_completions",
            "anthropic",
            "gemini",
            "gemini_interactions",
        ] {
            assert_eq!(
                resolve_adapter_definition(kind, json!({"user_agent": " \tcustom/1.0\tteam "}))
                    .unwrap()["user_agent"],
                "custom/1.0\tteam",
                "{kind}"
            );
        }
        let resolve =
            |value: &str| resolve_adapter_definition("gemini", json!({"user_agent": value}));
        assert!(resolve("\t ").unwrap().get("user_agent").is_none());
        for value in [
            "agent\r\nvalue",
            "agent\nvalue",
            "agent\0value",
            "agent\u{7f}",
            "agént",
        ] {
            let message = assert_invalid_provider_field(resolve(value), "user_agent");
            assert!(message.contains("gemini"));
        }
    }

    #[test]
    fn non_http_adapters_validate_and_discard_user_agents() {
        for kind in ["ollama", "gitlab", "amazon_bedrock"] {
            let resolve =
                |value: &str| resolve_adapter_definition(kind, json!({"user_agent": value}));
            for value in ["", "custom/1.0"] {
                assert!(
                    resolve(value).unwrap().get("user_agent").is_none(),
                    "{kind} with {value:?}"
                );
            }
            let message = assert_invalid_provider_field(resolve("agent\r\nvalue"), "user_agent");
            assert!(message.contains(kind));
        }
    }
}
