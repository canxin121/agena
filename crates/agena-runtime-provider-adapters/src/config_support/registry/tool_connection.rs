//! Resolve the selected provider's connection for bundled protocol tools.

use std::{collections::BTreeMap, sync::Arc};

use agena_domain::AGENA_USER_AGENT;
use agena_provider::{AnthropicDialectProfile, AuthResolveReason, OpenAiResponsesBackendConfig};
use agena_runtime_config::{ProviderAdapterDefinition, ProviderKind, ResolvedProviderConfig};
use agena_runtime_provider::{AuthMethodRegistry, CredentialVault, ManagedCredential};

use crate::{
    ProviderError,
    provider::{authenticated, utils},
};

use super::auth_resolution::{
    bind, configured_headers, effective_dialect, protocol_name, tool_protocol_base, uses_gateway,
};

/// Ephemeral connection data containing auth material.
pub struct ProviderToolConnection {
    pub base_url: String,
    pub messages_url: Option<String>,
    pub realtime_ws_url: Option<String>,
    pub headers: BTreeMap<String, String>,
    pub model: Option<String>,
    pub receipt_key: String,
    /// The host uses this handle to sign the final tool request, when required.
    pub signing_credential: Option<ManagedCredential>,
}

pub async fn resolve_provider_tool_connection(
    provider_id: &str,
    config: &ResolvedProviderConfig,
    protocol: &str,
    selected_adapter: Option<&str>,
    selected_model: &str,
    auth_methods: &AuthMethodRegistry,
    vault: Arc<CredentialVault>,
) -> Result<ProviderToolConnection, ProviderError> {
    let (kinds, default_header, default_scheme): (&[ProviderKind], _, _) = match protocol {
        "chatgpt" => (
            &[
                ProviderKind::OpenAiResponses,
                ProviderKind::OpenAiChatCompletions,
            ],
            "authorization",
            Some("Bearer"),
        ),
        "claude" => (&[ProviderKind::Anthropic], "x-api-key", None),
        "gemini" => (
            &[ProviderKind::Gemini, ProviderKind::GeminiInteractions],
            "x-goog-api-key",
            None,
        ),
        _ => {
            return Err(ProviderError::Config(
                "unknown bundled tool protocol".into(),
            ));
        }
    };
    if !config.enabled {
        return Err(ProviderError::Config(
            "the current provider is disabled".into(),
        ));
    }
    let credential = bind(provider_id, config, auth_methods, vault)?;
    let dialect = effective_dialect(config, &credential);
    let is_enabled = |kind: &ProviderKind| {
        config
            .adapters
            .get(kind)
            .is_some_and(|adapter| adapter.enabled)
    };
    let kind = selected_adapter
        .and_then(|id| id.parse::<ProviderKind>().ok())
        .filter(|kind| kinds.contains(kind) && is_enabled(kind))
        .or_else(|| {
            kinds.iter().copied().filter(is_enabled).find(|kind| {
                config.models.iter().any(|((adapter, model), route)| {
                    route.enabled && adapter == protocol_name(*kind) && model == selected_model
                })
            })
        })
        .or_else(|| kinds.iter().copied().find(is_enabled))
        .or_else(|| {
            kinds.iter().copied().find(|kind| {
                credential
                    .descriptor()
                    .supports_protocol(protocol_name(*kind))
            })
        })
        .ok_or_else(|| {
            ProviderError::Config(format!(
                "auth method {} does not support the {protocol} tool protocol",
                credential.method_id()
            ))
        })?;
    if uses_gateway(kind, &dialect) {
        return Err(ProviderError::Config(
            "the GitLab Duo gateway requires a Direct Access model request".into(),
        ));
    }

    let mut auth = credential
        .resolve_auth(false, AuthResolveReason::Initial)
        .await?;
    let endpoint_override = auth.endpoint_override.as_deref();
    let base_url = tool_protocol_base(kind, config, &dialect, endpoint_override)?;
    let mut headers = dialect.request_rules.static_headers.clone();
    let mut messages_url = None;
    let mut realtime_ws_url = None;
    let mut key_header = default_header;
    let mut key_scheme = default_scheme;

    if let Some(adapter) = config.adapters.get(&kind).filter(|adapter| adapter.enabled) {
        match &adapter.definition {
            ProviderAdapterDefinition::OpenAiResponses(adapter) => {
                key_header = &adapter.options.auth_header;
                key_scheme = adapter.options.auth_scheme.as_deref();
                headers = configured_headers(adapter, &headers);
            }
            ProviderAdapterDefinition::OpenAiChatCompletions(adapter) => {
                key_header = &adapter.options.auth_header;
                key_scheme = adapter.options.auth_scheme.as_deref();
                headers = configured_headers(adapter, &headers);
            }
            ProviderAdapterDefinition::Anthropic(adapter) => {
                messages_url = adapter
                    .options
                    .messages_url
                    .clone()
                    .filter(|_| endpoint_override.is_none());
                key_header = &adapter.options.auth_header;
                key_scheme = adapter.options.auth_scheme.as_deref();
                headers = configured_headers(adapter, &headers);
                if let Some(beta) = &adapter.options.extra_beta_header {
                    headers
                        .entry("anthropic-beta".into())
                        .or_insert_with(|| beta.clone());
                }
            }
            ProviderAdapterDefinition::Gemini(adapter) => {
                realtime_ws_url = adapter
                    .options
                    .realtime_ws_url
                    .clone()
                    .filter(|_| endpoint_override.is_none());
                if let Some(header) = &adapter.options.auth_header {
                    key_header = header;
                    key_scheme = adapter.options.auth_scheme.as_deref();
                }
                headers = configured_headers(adapter, &headers);
            }
            ProviderAdapterDefinition::GeminiInteractions(adapter) => {
                if let Some(header) = &adapter.options.auth_header {
                    key_header = header;
                    key_scheme = adapter.options.auth_scheme.as_deref();
                }
                headers = configured_headers(adapter, &headers);
            }
            _ => {
                return Err(ProviderError::Config(
                    "the selected adapter has no bundled tool protocol".into(),
                ));
            }
        }
    }
    if dialect.openai_responses_backend == Some(OpenAiResponsesBackendConfig::ChatgptCodex)
        && kind == ProviderKind::OpenAiResponses
    {
        headers
            .entry("originator".into())
            .or_insert_with(|| agena_domain::AGENA_CLIENT_NAME.into());
    }
    if kind == ProviderKind::Anthropic
        && dialect.anthropic_profile == Some(AnthropicDialectProfile::GithubCopilot)
    {
        headers
            .entry("openai-intent".into())
            .or_insert_with(|| "conversation-edits".into());
        if messages_url.is_none() && url::Url::parse(&base_url).is_ok_and(|url| url.path() == "/") {
            messages_url = Some(utils::append_provider_url_path(&base_url, "v1/messages")?);
        }
    }
    if !headers
        .keys()
        .any(|name| name.eq_ignore_ascii_case("user-agent"))
    {
        headers.insert("user-agent".into(), AGENA_USER_AGENT.into());
    }
    let generic_key = authenticated::is_generic_key(credential.method_id());
    let receipt_key = if generic_key {
        authenticated::bearer_value(&auth)
            .unwrap_or_default()
            .to_owned()
    } else {
        auth.principal_fingerprint.clone()
    };
    if generic_key {
        authenticated::render_key_header(&mut auth, key_header, key_scheme);
    }
    for (name, value) in auth.headers {
        headers.retain(|existing, _| !existing.eq_ignore_ascii_case(&name));
        headers.insert(name, value);
    }
    for (name, value) in &headers {
        if http::HeaderName::from_bytes(name.as_bytes()).is_err()
            || http::HeaderValue::from_str(value).is_err()
        {
            return Err(ProviderError::Config(
                "invalid current provider HTTP header".into(),
            ));
        }
    }
    let with_query = |endpoint: String| {
        let mut url = url::Url::parse(&endpoint)
            .map_err(|_| ProviderError::Config("invalid current provider endpoint".into()))?;
        authenticated::apply_query(&mut url, &auth.query_params);
        Ok::<String, ProviderError>(utils::normalize_base_url(url.as_str()))
    };
    Ok(ProviderToolConnection {
        base_url: with_query(base_url)?,
        messages_url: messages_url.map(with_query).transpose()?,
        realtime_ws_url: realtime_ws_url.map(with_query).transpose()?,
        model: Some(selected_model.trim().to_owned()).filter(|model| !model.is_empty()),
        headers,
        receipt_key,
        signing_credential: credential.supports_request_signing().then_some(credential),
    })
}
