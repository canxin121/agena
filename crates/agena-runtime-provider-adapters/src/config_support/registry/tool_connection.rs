//! Connection resolution for bundled protocol tools. Protocol selection does
//! not select a different provider or invent a vendor endpoint.
use std::collections::BTreeMap;

use agena_provider::{AuthRefreshStrategy, AuthSecretSelector};

use super::*;

/// Ephemeral, sensitive connection data; never serialize or log this value.
pub struct ProviderToolConnection {
    pub base_url: String,
    pub messages_url: Option<String>,
    pub realtime_ws_url: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub model: Option<String>,
    pub receipt_key: String,
}

fn compatible(definition: &ProviderAdapterDefinition, protocol: &str) -> bool {
    matches!(
        (definition, protocol),
        (ProviderAdapterDefinition::OpenAiResponses(_), "chatgpt")
            | (
                ProviderAdapterDefinition::OpenAiChatCompletions(_),
                "chatgpt"
            )
            | (ProviderAdapterDefinition::Anthropic(_), "claude")
            | (ProviderAdapterDefinition::Gemini(_), "gemini")
            | (ProviderAdapterDefinition::GeminiInteractions(_), "gemini")
    )
}

pub(super) fn tool_base_url(
    provider_id: &str,
    auth: &ProviderAuthConfig,
    kind: HttpAdapterKind,
) -> Result<String, ConfigError> {
    let (base, paths) = provider_endpoint_root(auth, provider_id)?;
    let mut url = parse_http_base_url(base)?;
    let path = http_adapter_protocol_path(paths, kind)
        .trim()
        .trim_matches('/');
    if path.is_empty() || path_ends_with(&url, path) {
        return Ok(render_base_url(url));
    }
    // SDK-style gateways may already include a configured protocol prefix.
    if let Some(prefix) = [&paths.openai, &paths.anthropic, &paths.gemini]
        .into_iter()
        .map(|value| value.trim().trim_matches('/'))
        .filter(|prefix| !prefix.is_empty() && path_ends_with(&url, prefix))
        .max_by_key(|prefix| prefix.len())
    {
        let mut segments = url.path_segments_mut().map_err(|_| {
            ConfigError::Validation("provider base URL has no path segments".to_owned())
        })?;
        for _ in prefix.split('/') {
            segments.pop();
        }
    }
    crate::provider::utils::append_url_path_segments(&mut url, path)
        .map_err(|error| ConfigError::Validation(error.to_string()))?;
    Ok(render_base_url(url))
}

/// Reuses provider endpoint normalization, managed credential precedence and
/// adapter headers. A gateway may serve a protocol without a configured chat
/// adapter for it; such requests still use this provider's protocol paths.
pub async fn resolve_provider_tool_connection(
    provider_id: &str,
    resolved: &ResolvedProviderConfig,
    protocol: &str,
    selected_adapter: Option<&str>,
    selected_model: &str,
    env: &dyn ConfigEnvironment,
) -> Result<ProviderToolConnection, ConfigError> {
    let kind = match protocol {
        "chatgpt" => HttpAdapterKind::OpenAi,
        "claude" => HttpAdapterKind::Anthropic,
        "gemini" => HttpAdapterKind::Gemini,
        _ => {
            return Err(ConfigError::Validation(
                "unknown bundled tool protocol".into(),
            ));
        }
    };
    if !resolved.enabled {
        return Err(ConfigError::Validation(
            "the current provider is disabled".into(),
        ));
    }
    // Dedicated OAuth backends (Codex, Copilot, GitLab, etc.) are not generic
    // vendor APIs. Never forward their credentials to an invented endpoint.
    let base_url = tool_base_url(provider_id, &resolved.auth, kind)?;
    let stored_auth = load_managed_auth(Some(provider_id), env).await?;
    let credential = api_auth_managed_credential(
        provider_id,
        "api_key",
        &resolved.auth,
        AuthSecretSelector::AccessOrApiKey,
        AuthRefreshStrategy::ReloadFromStore,
        CredentialLookup {
            env,
            managed: ManagedCredentialLookup::Resolved(stored_auth.as_ref()),
        },
        true,
    )?;
    let key = credential
        .credential
        .resolve()
        .await
        .map_err(|error| ConfigError::Validation(error.to_string()))?;

    let routed_adapter = selected_adapter.map(ToOwned::to_owned).or_else(|| {
        resolved
            .models
            .iter()
            .filter(|(_, route)| route.enabled)
            .filter_map(|(route, _)| parse_adapter_model_ref(provider_id, route).ok())
            .filter(|(id, model)| {
                model == selected_model
                    && resolved
                        .adapters
                        .get(id)
                        .is_some_and(|adapter| adapter.enabled)
            })
            .map(|(id, _)| id)
            .min()
    });
    let selected = routed_adapter
        .as_deref()
        .and_then(|id| resolved.adapters.get_key_value(id))
        .filter(|(_, adapter)| adapter.enabled && compatible(&adapter.definition, protocol));
    let adapter = selected.or_else(|| {
        resolved
            .adapters
            .iter()
            .find(|(_, adapter)| adapter.enabled && compatible(&adapter.definition, protocol))
    });
    // The tool's protocol chooses connection details, not the request model.
    // Callers may override this session default with input.model; vendor and
    // operation suitability are documented rather than guessed from an adapter.
    let model = Some(selected_model.trim().to_owned()).filter(|model| !model.is_empty());
    let mut headers = BTreeMap::new();
    let mut messages_url = None;
    let mut realtime_ws_url = None;
    let (mut auth_header, mut auth_scheme) = match protocol {
        "chatgpt" => ("authorization".to_owned(), Some("Bearer".to_owned())),
        "claude" => ("x-api-key".to_owned(), None),
        _ => ("x-goog-api-key".to_owned(), None),
    };
    if let Some((_, adapter)) = adapter {
        macro_rules! adapter_headers {
            ($config:expr) => {
                for (name, value) in http_adapter_extra_headers($config) {
                    headers.insert(name.to_ascii_lowercase(), value);
                }
            };
        }
        match &adapter.definition {
            ProviderAdapterDefinition::OpenAiResponses(config) => {
                auth_header = config.options.auth_header.clone();
                auth_scheme = config.options.auth_scheme.clone();
                adapter_headers!(config);
            }
            ProviderAdapterDefinition::OpenAiChatCompletions(config) => {
                auth_header = config.options.auth_header.clone();
                auth_scheme = config.options.auth_scheme.clone();
                adapter_headers!(config);
            }
            ProviderAdapterDefinition::Anthropic(config) => {
                messages_url = config.options.messages_url.clone();
                auth_header = config.options.auth_header.clone();
                auth_scheme = config.options.auth_scheme.clone();
                adapter_headers!(config);
                if let Some(beta) = &config.options.extra_beta_header {
                    headers.insert("anthropic-beta".into(), beta.clone());
                }
            }
            ProviderAdapterDefinition::Gemini(config) => {
                realtime_ws_url = config.options.realtime_ws_url.clone();
                if let Some(header) = &config.options.auth_header {
                    auth_header = header.clone();
                    auth_scheme = config.options.auth_scheme.clone();
                }
                adapter_headers!(config);
            }
            ProviderAdapterDefinition::GeminiInteractions(config) => {
                if let Some(header) = &config.options.auth_header {
                    auth_header = header.clone();
                    auth_scheme = config.options.auth_scheme.clone();
                }
                adapter_headers!(config);
            }
            _ => unreachable!("adapter was filtered by protocol"),
        }
    } else {
        headers.insert("user-agent".into(), AGENA_USER_AGENT.to_owned());
    }
    headers.insert(
        auth_header.to_ascii_lowercase(),
        crate::provider::utils::auth_header_value(auth_scheme.as_deref(), &key),
    );
    for (name, value) in &headers {
        if reqwest::header::HeaderName::from_bytes(name.as_bytes()).is_err()
            || reqwest::header::HeaderValue::from_str(value).is_err()
        {
            return Err(ConfigError::Validation(
                "invalid current provider HTTP header".into(),
            ));
        }
    }
    Ok(ProviderToolConnection {
        realtime_ws_url,
        base_url,
        messages_url,
        headers,
        model,
        receipt_key: key,
    })
}
