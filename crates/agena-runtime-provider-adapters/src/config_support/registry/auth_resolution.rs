use std::{collections::BTreeMap, sync::Arc};

use agena_provider::{
    AdapterDialectPatch, AnthropicDialectProfile, GatewayDriverKind, OpenAiDialectProfile,
    OpenAiResponsesBackendConfig, ProviderProtocolPathsConfig,
};
use agena_runtime_config::{
    HttpProviderAdapterConfig, ProviderAdapterDefinition, ProviderKind, ResolvedProviderConfig,
};
use agena_runtime_provider::{
    AuthMethodRegistry, CredentialVault, ManagedCredential,
    config_support::managed_provider_credential,
};

use crate::{
    ProviderError,
    auth_methods::{aws_sigv4, gitlab_duo},
    provider::{authenticated::protocol_base, utils},
};

pub(super) const LIST_MODELS_DEFAULT_MODEL_ID: &str = "__list_models__";

pub(super) const fn protocol_name(kind: ProviderKind) -> &'static str {
    match kind {
        ProviderKind::Ollama => "ollama",
        ProviderKind::OpenAiResponses => "openai_responses",
        ProviderKind::OpenAiChatCompletions => "openai_chat_completions",
        ProviderKind::Anthropic => "anthropic",
        ProviderKind::Gemini => "gemini",
        ProviderKind::GeminiInteractions => "gemini_interactions",
        ProviderKind::Gitlab => "gitlab",
        ProviderKind::AmazonBedrock => "amazon_bedrock",
    }
}

pub(super) fn effective_dialect(
    config: &ResolvedProviderConfig,
    credential: &ManagedCredential,
) -> AdapterDialectPatch {
    let normalize = |mut dialect: AdapterDialectPatch| {
        dialect.request_rules.static_headers = dialect
            .request_rules
            .static_headers
            .into_iter()
            .map(|(name, value)| (name.to_ascii_lowercase(), value))
            .collect();
        dialect
    };
    let method = normalize(credential.descriptor().dialect.clone().unwrap_or_default());
    match config.dialect.clone() {
        Some(patch) => method.merge_over(&normalize(patch)),
        None => method,
    }
}

pub(super) fn bind(
    provider_id: &str,
    config: &ResolvedProviderConfig,
    registry: &AuthMethodRegistry,
    vault: Arc<CredentialVault>,
) -> Result<ManagedCredential, ProviderError> {
    managed_provider_credential(provider_id, config, registry, vault)
}

pub(super) fn uses_gateway(kind: ProviderKind, dialect: &AdapterDialectPatch) -> bool {
    kind == ProviderKind::Gitlab
        || dialect.gateway_driver == Some(GatewayDriverKind::GitlabDuo)
            && matches!(
                kind,
                ProviderKind::OpenAiResponses
                    | ProviderKind::OpenAiChatCompletions
                    | ProviderKind::Anthropic
            )
}

pub(super) fn protocol_path(
    kind: ProviderKind,
    config: &ResolvedProviderConfig,
    dialect: &AdapterDialectPatch,
) -> String {
    let configured = &config.endpoint.protocol_paths;
    let defaults = ProviderProtocolPathsConfig::default();
    let dialect_paths = dialect.default_protocol_paths.as_ref();
    let codex = kind == ProviderKind::OpenAiResponses
        && dialect.openai_responses_backend.or_else(|| {
            config
                .adapters
                .get(&kind)
                .and_then(|adapter| match &adapter.definition {
                    ProviderAdapterDefinition::OpenAiResponses(adapter) => {
                        Some(adapter.options.backend)
                    }
                    _ => None,
                })
        }) == Some(OpenAiResponsesBackendConfig::ChatgptCodex);
    let (actual, standard, new_default, use_root) = match kind {
        ProviderKind::OpenAiResponses | ProviderKind::OpenAiChatCompletions => (
            &configured.openai,
            &defaults.openai,
            dialect_paths.map(|paths| &paths.openai),
            codex || dialect.openai_profile == Some(OpenAiDialectProfile::GithubCopilot),
        ),
        ProviderKind::Anthropic => (
            &configured.anthropic,
            &defaults.anthropic,
            dialect_paths.map(|paths| &paths.anthropic),
            dialect.anthropic_profile == Some(AnthropicDialectProfile::GithubCopilot),
        ),
        ProviderKind::Gemini | ProviderKind::GeminiInteractions => (
            &configured.gemini,
            &defaults.gemini,
            dialect_paths.map(|paths| &paths.gemini),
            false,
        ),
        _ => return String::new(),
    };
    if actual != standard {
        actual.clone()
    } else if let Some(default) = new_default {
        default.clone()
    } else if use_root {
        String::new()
    } else {
        actual.clone()
    }
}

pub(super) fn adapter_base(
    kind: ProviderKind,
    config: &ResolvedProviderConfig,
    dialect: &AdapterDialectPatch,
    adapter_base_url: Option<&str>,
) -> Result<String, ProviderError> {
    let configured = adapter_base_url.or(config.endpoint.base_url.as_deref());
    let default = dialect.default_base_url.as_deref();
    let root = if dialect.lock_base_url == Some(true) {
        default.ok_or_else(|| {
            ProviderError::Config("a locked adapter dialect requires a default base URL".into())
        })?
    } else if let Some(root) = configured.or(default) {
        root
    } else {
        let bedrock;
        match kind {
            ProviderKind::OpenAiResponses
            | ProviderKind::OpenAiChatCompletions
            | ProviderKind::Anthropic
            | ProviderKind::Gemini
            | ProviderKind::GeminiInteractions => {
                if config.auth.method.is_core_or_builtin() {
                    return Err(ProviderError::Config(format!(
                        "{} requires a provider endpoint",
                        protocol_name(kind),
                    )));
                }
                // A plugin may supply the entire endpoint in resolve_auth.
                return Ok(String::new());
            }
            ProviderKind::Ollama => "http://localhost:11434",
            ProviderKind::Gitlab => {
                return Ok(gitlab_duo::instance_url(
                    config
                        .auth
                        .config_str("instance_url")
                        .unwrap_or(gitlab_duo::DEFAULT_INSTANCE),
                )?
                .into());
            }
            ProviderKind::AmazonBedrock => {
                let region = aws_sigv4::region(&config.auth.config);
                if !region
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
                {
                    return Err(ProviderError::Config(
                        "invalid Amazon Bedrock region".into(),
                    ));
                }
                let suffix = if region.starts_with("cn-") {
                    "amazonaws.com.cn"
                } else {
                    "amazonaws.com"
                };
                bedrock = format!("https://bedrock-runtime.{region}.{suffix}");
                return protocol_base(&bedrock, "");
            }
        }
    };
    let path = protocol_path(kind, config, dialect);
    if adapter_base_url.is_none() {
        return replace_sibling_protocol_suffix(root, &path, config, dialect);
    }
    protocol_base(root, &path)
}

fn replace_sibling_protocol_suffix(
    root: &str,
    path: &str,
    config: &ResolvedProviderConfig,
    dialect: &AdapterDialectPatch,
) -> Result<String, ProviderError> {
    let base = protocol_base(root, "")?;
    if path.trim_matches('/').is_empty() {
        return Ok(base);
    }
    let mut url = url::Url::parse(&base)
        .map_err(|_| ProviderError::Config("invalid provider base URL".into()))?;
    // Some gateways save a versioned base for the selected chat protocol.
    // Replace that prefix when another protocol is used on the same host.
    let ends_with = |prefix: &str| {
        let prefix = prefix.trim_matches('/');
        !prefix.is_empty()
            && url
                .path()
                .trim_end_matches('/')
                .strip_suffix(prefix)
                .is_some_and(|root| root.ends_with('/'))
    };
    if !ends_with(path)
        && let Some(other) = [
            ProviderKind::OpenAiChatCompletions,
            ProviderKind::Anthropic,
            ProviderKind::Gemini,
        ]
        .map(|kind| protocol_path(kind, config, dialect))
        .into_iter()
        .filter(|prefix| ends_with(prefix))
        .max_by_key(String::len)
    {
        let mut segments = url
            .path_segments_mut()
            .map_err(|_| ProviderError::Config("provider base URL has no path segments".into()))?;
        segments.pop_if_empty();
        for _ in other.trim_matches('/').split('/') {
            segments.pop();
        }
    }
    protocol_base(url.as_str(), path)
}

pub(super) fn tool_protocol_base(
    kind: ProviderKind,
    config: &ResolvedProviderConfig,
    dialect: &AdapterDialectPatch,
    endpoint_override: Option<&str>,
) -> Result<String, ProviderError> {
    let path = protocol_path(kind, config, dialect);
    if let Some(override_url) = endpoint_override {
        return replace_sibling_protocol_suffix(override_url, &path, config, dialect);
    }
    if dialect.lock_base_url == Some(true) {
        return adapter_base(kind, config, dialect, None);
    }
    let Some(base) = config
        .endpoint
        .base_url
        .as_deref()
        .or(dialect.default_base_url.as_deref())
    else {
        return Err(ProviderError::Config(
            "the current provider has no tool endpoint".into(),
        ));
    };
    replace_sibling_protocol_suffix(base, &path, config, dialect)
}

pub(super) fn configured_headers<T>(
    adapter: &HttpProviderAdapterConfig<T>,
    static_headers: &BTreeMap<String, String>,
) -> BTreeMap<String, String> {
    let mut headers = BTreeMap::new();
    for (name, value) in static_headers.iter().chain(&adapter.extra_headers) {
        if !name.eq_ignore_ascii_case("user-agent") || adapter.user_agent.is_none() {
            headers.insert(name.to_ascii_lowercase(), value.clone());
        }
    }
    if let Some(user_agent) = &adapter.user_agent {
        headers.insert("user-agent".into(), user_agent.clone());
    }
    headers
}

pub(super) fn default_model(config: &ResolvedProviderConfig, kind: ProviderKind) -> &str {
    config
        .models
        .iter()
        .find(|((id, _), model)| id == protocol_name(kind) && model.enabled)
        .map_or(LIST_MODELS_DEFAULT_MODEL_ID, |((_, id), _)| id)
}

pub(super) fn gateway_options(
    config: &ResolvedProviderConfig,
    dedicated: Option<&agena_runtime_config::GitlabProviderOptions>,
    base_model: &str,
    extra_headers: BTreeMap<String, String>,
) -> Result<agena_provider::GitlabProviderConfig, ProviderError> {
    let url = dedicated
        .and_then(|adapter| adapter.instance_url.as_deref())
        .or_else(|| config.auth.config_str("instance_url"))
        .or(config.endpoint.base_url.as_deref());
    let gateway = dedicated
        .and_then(|adapter| adapter.ai_gateway_url.as_deref())
        .or_else(|| config.auth.config_str("ai_gateway_url"))
        .unwrap_or(gitlab_duo::DEFAULT_GATEWAY);
    let gateway = protocol_base(gateway, "")?;
    let mut ai_gateway_headers = std::collections::HashMap::new();
    if let Some(headers) = config
        .auth
        .config
        .get("ai_gateway_headers")
        .and_then(serde_json::Value::as_object)
    {
        for (name, value) in headers {
            let value = value.as_str().ok_or_else(|| {
                ProviderError::Config("GitLab gateway headers must be strings".into())
            })?;
            utils::insert_header_case_insensitive(&mut ai_gateway_headers, name, value);
        }
    }
    let mut feature_flags = std::collections::HashMap::new();
    if let Some(flags) = config
        .auth
        .config
        .get("feature_flags")
        .and_then(serde_json::Value::as_object)
    {
        for (name, value) in flags {
            let value = value.as_bool().ok_or_else(|| {
                ProviderError::Config("GitLab feature flags must be booleans".into())
            })?;
            feature_flags.insert(name.clone(), value);
        }
    }
    if let Some(dedicated) = dedicated {
        for (name, value) in &dedicated.ai_gateway_headers {
            utils::insert_header_case_insensitive(&mut ai_gateway_headers, name, value);
        }
        feature_flags.extend(dedicated.feature_flags.clone());
    }
    for (name, value) in extra_headers {
        utils::insert_header_case_insensitive(&mut ai_gateway_headers, name, value);
    }
    Ok(agena_provider::GitlabProviderConfig {
        // An empty value lets the OAuth credential supply its issuing instance.
        instance_url: url
            .map(gitlab_duo::instance_url)
            .transpose()?
            .map(Into::into)
            .unwrap_or_default(),
        ai_gateway_url: gateway,
        default_model: base_model.into(),
        ai_gateway_headers,
        feature_flags,
    })
}
