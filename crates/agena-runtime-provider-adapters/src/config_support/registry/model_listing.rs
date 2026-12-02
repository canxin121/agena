use agena_domain::{AdapterId, ProviderId};
use agena_runtime_provider::config_support::{
    OPENAI_CODEX_BASE_URL, ProviderAdapterModelProbes, copilot_connection_base,
    managed_provider_auth_data, provider_gitlab_endpoints, resolved_gitlab_auth,
};

use super::{
    AdapterBuildContext, AmazonBedrockAdapter, CatalogedModelsProvider, ConfigEnvironment,
    ConfigError, CredentialLookup, GitlabBackend, HttpAdapterKind, LIST_MODELS_DEFAULT_MODEL_ID,
    ManagedCredentialLookup, ModelCatalogSnapshot, ProviderAdapterDefinition,
    ProviderAdapterModelsResult, ProviderApiAuthConfig, ProviderAuthConfig, ResolvedProviderConfig,
    build_adapter_provider, gitlab_credential_proxy_base_url, gitlab_direct_endpoints,
    gitlab_proxy_base_url, load_managed_auth, parse_adapter_model_ref, provider_endpoint_root,
    resolve_http_adapter_base_url,
};

/// Origins that model discovery may contact, for tool permission checks before
/// the registry performs any network I/O. Configured-only adapters need no grant.
pub fn provider_model_discovery_targets(
    provider_id: &str,
    config: &ResolvedProviderConfig,
) -> Result<Vec<String>, ConfigError> {
    let auth = resolved_gitlab_auth(config)?;
    let gitlab = provider_gitlab_endpoints(config)
        .map_err(|error| ConfigError::Validation(error.to_string()))?;
    let mut targets = std::collections::BTreeSet::new();
    let mut stored_copilot = None;
    for adapter in config.adapters.values().filter(|a| {
        a.enabled
            && !matches!(
                a.model_discovery,
                agena_provider::ProviderModelDiscoveryConfig::ConfiguredOnly
            )
    }) {
        let custom_models_url = match &adapter.definition {
            ProviderAdapterDefinition::OpenAiResponses(c) => c.options.models_url.as_ref(),
            ProviderAdapterDefinition::OpenAiChatCompletions(c) => c.options.models_url.as_ref(),
            ProviderAdapterDefinition::Anthropic(c) => c.options.models_url.as_ref(),
            _ => None,
        };
        if let Some(url) = custom_models_url {
            targets.insert(url.clone());
        }
        if let ProviderAuthConfig::Credential(credential) = &auth
            && credential.issuer() == agena_provider::CredentialIssuer::GithubCopilot
            && stored_copilot.is_none()
        {
            let record = managed_provider_auth_data(provider_id)
                .map_err(|error| ConfigError::Validation(error.to_string()))?;
            stored_copilot = Some(record);
        }
        if let Some(base) = resolved_adapter_models_base_url(
            provider_id,
            &auth,
            &adapter.definition,
            stored_copilot.as_ref().and_then(Option::as_ref),
        )? {
            if let ProviderAdapterDefinition::AmazonBedrock(_) = &adapter.definition
                && let ProviderAuthConfig::Api(ProviderApiAuthConfig::BedrockSigv4 {
                    region, ..
                }) = &auth
            {
                let (endpoint, _) = AmazonBedrockAdapter::resolve_discovery_endpoint(&base, region)
                    .map_err(|error| ConfigError::Validation(error.to_string()))?;
                let origin = endpoint.origin();
                if !url::Url::parse(&base).is_ok_and(|base| base.origin() == origin) {
                    targets.insert(origin.ascii_serialization());
                }
            }
            if !base.trim().is_empty() {
                targets.insert(base);
            }
        }
        if let Some(gitlab) = &gitlab
            && (matches!(adapter.definition, ProviderAdapterDefinition::Gitlab(_))
                || matches!(&auth, ProviderAuthConfig::Api(api) if api.gitlab().is_some())
                || matches!(&auth, ProviderAuthConfig::Credential(credential) if credential.gitlab().is_some()))
        {
            targets.insert(gitlab.instance_url.clone());
        }
        if matches!(&auth, ProviderAuthConfig::Credential(credential)
            if credential.issuer() == agena_provider::CredentialIssuer::OpenaiChatgpt)
        {
            targets.insert("https://auth.openai.com".to_owned());
        }
    }
    Ok(targets.into_iter().collect())
}

pub async fn list_provider_adapter_models(
    provider_id: &str,
    auth: &ProviderAuthConfig,
    adapters: &ProviderAdapterModelProbes,
    catalog: Option<&ModelCatalogSnapshot>,
    client: reqwest::Client,
    env: &dyn ConfigEnvironment,
) -> Vec<ProviderAdapterModelsResult> {
    let mut results = Vec::new();
    for (adapter_id, adapter) in adapters.iter() {
        let saved = adapters.saved_credentials(adapter_id);
        let auth = saved.map_or(auth, |(_, auth)| auth);
        let resolved_base_url =
            resolved_adapter_models_base_url(provider_id, auth, &adapter.definition, None)
                .ok()
                .flatten();
        if !adapter.enabled {
            results.push(ProviderAdapterModelsResult {
                adapter_id: adapter_id.clone(),
                enabled: false,
                resolved_base_url,
                models: Vec::new(),
                failure: None,
            });
            continue;
        }

        if matches!(
            adapter.model_discovery,
            agena_provider::ProviderModelDiscoveryConfig::ConfiguredOnly
        ) {
            results.push(ProviderAdapterModelsResult {
                adapter_id: adapter_id.clone(),
                enabled: true,
                resolved_base_url,
                models: adapters.configured_models(adapter_id).to_vec(),
                failure: None,
            });
            continue;
        }

        let stored = match load_managed_auth(saved.map(|(id, _)| id), env).await {
            Ok(stored) => stored,
            Err(error) => {
                results.push(ProviderAdapterModelsResult {
                    adapter_id: adapter_id.clone(),
                    enabled: true,
                    resolved_base_url,
                    models: Vec::new(),
                    failure: Some(adapter_models_config_failure(
                        provider_id,
                        adapter_id,
                        &error,
                    )),
                });
                continue;
            }
        };
        let resolved_base_url = resolved_adapter_models_base_url(
            provider_id,
            auth,
            &adapter.definition,
            stored.as_ref().map(|record| &record.auth),
        )
        .ok()
        .flatten();
        let provider = match build_adapter_provider(
            provider_id,
            adapter_id.as_ref(),
            adapter,
            LIST_MODELS_DEFAULT_MODEL_ID,
            auth,
            AdapterBuildContext {
                client: client.clone(),
                credentials: CredentialLookup {
                    env,
                    managed: ManagedCredentialLookup::Resolved(stored.as_ref()),
                },
                config_path: None,
            },
        ) {
            Ok(provider) => provider,
            Err(err) => {
                let failure = adapter_models_config_failure(provider_id, adapter_id, &err);
                results.push(ProviderAdapterModelsResult {
                    adapter_id: adapter_id.clone(),
                    enabled: true,
                    resolved_base_url,
                    models: Vec::new(),
                    failure: Some(failure),
                });
                continue;
            }
        };
        // Model discovery uses a fresh adapter instead of the configured runtime
        // provider. Apply the same catalog baseline so draft and saved listings
        // expose the limits and capabilities used by actual sessions.
        let provider = if let Some(catalog) = catalog {
            CatalogedModelsProvider::new(provider, catalog.merged_models().into_provider_catalog())
        } else {
            provider
        };

        match provider.list_models().await {
            Ok(mut models) => {
                let mut seen = std::collections::BTreeSet::new();
                models.retain(|model| seen.insert(model.id.clone()));
                for model in &mut models {
                    model.provider_id = ProviderId::new(provider_id.to_owned());
                    model.adapter_id = Some(AdapterId::new(adapter_id.clone()));
                    let catalog_model_id =
                        agena_provider::normalized_catalog_model_id(model.id.as_ref());
                    if !catalog_model_id.is_empty() {
                        model.catalog_model_id = Some(agena_domain::ModelId::new(catalog_model_id));
                    }
                    let fallback = provider.model_capabilities_for_adapter(None, &model.id);
                    model.capabilities = model
                        .capabilities
                        .clone()
                        .merged_with_fallbacks_from(&fallback);
                    let metadata_fallback = provider.model_metadata_for_adapter(None, &model.id);
                    model.metadata = model
                        .metadata
                        .clone()
                        .merged_with_fallbacks_from(&metadata_fallback);
                    if model.thinking_modes.is_empty() {
                        model.thinking_modes =
                            provider.model_thinking_modes_for_adapter(None, &model.id);
                    }
                    if model.speed_modes.is_empty() {
                        model.speed_modes = provider.model_speed_modes_for_adapter(None, &model.id);
                    }
                }
                results.push(ProviderAdapterModelsResult {
                    adapter_id: adapter_id.clone(),
                    enabled: true,
                    resolved_base_url,
                    models,
                    failure: None,
                });
            }
            Err(err) => {
                let failure = adapter_models_failure(provider_id, adapter_id, &err);
                results.push(ProviderAdapterModelsResult {
                    adapter_id: adapter_id.clone(),
                    enabled: true,
                    resolved_base_url,
                    models: Vec::new(),
                    failure: Some(failure),
                });
            }
        }
    }
    results.sort_by(|left, right| left.adapter_id.cmp(&right.adapter_id));
    results
}

fn adapter_models_config_failure(
    provider_id: &str,
    adapter_id: &str,
    error: &ConfigError,
) -> agena_failure::Failure {
    use agena_failure::{
        Failure, FailureCategory, FailureCode, FailureImpact, FailureResponsibility,
        RecoveryDirective, RetryDirective, UserPresentation,
    };

    let failure = Failure::new(
        FailureCode::new("provider.misconfigured"),
        FailureCategory::InvalidInput,
        FailureResponsibility::Caller,
        RetryDirective::CorrectInput,
        RecoveryDirective::OpenSettings,
        FailureImpact::RuntimeDegraded,
        UserPresentation::new(
            "provider.misconfigured",
            "The provider is not configured correctly. Review its settings.",
        ),
    );
    tracing::warn!(
        failure_id = %failure.id,
        provider = %provider_id,
        adapter = %adapter_id,
        diagnostic = %error,
        "provider model listing setup failed"
    );
    failure
}

fn adapter_models_failure(
    provider_id: &str,
    adapter_id: &str,
    error: &agena_runtime_provider::ProviderError,
) -> agena_failure::Failure {
    use agena_failure::{
        Failure, FailureCategory, FailureCode, FailureImpact, FailureResponsibility,
        RecoveryDirective, RetryDirective, UserPresentation,
    };
    use agena_provider::ProviderErrorKind;

    let kind = error.provider_error_kind();
    let (code, category, responsibility, retry, recovery, fallback) = match kind {
        Some(ProviderErrorKind::Authentication) => (
            "provider.authentication_rejected",
            FailureCategory::AuthenticationRequired,
            FailureResponsibility::Caller,
            RetryDirective::AfterUserAction,
            RecoveryDirective::OpenSettings,
            "The provider rejected authentication while listing models. Check its credentials and settings.",
        ),
        Some(ProviderErrorKind::RateLimited) => (
            "provider.rate_limited",
            FailureCategory::RateLimited,
            FailureResponsibility::Dependency,
            RetryDirective::Backoff,
            RecoveryDirective::Retry,
            "The provider is rate-limiting model discovery. Try again shortly.",
        ),
        Some(ProviderErrorKind::Timeout | ProviderErrorKind::Connection) => (
            "provider.connection_failed",
            FailureCategory::Timeout,
            FailureResponsibility::Dependency,
            RetryDirective::Backoff,
            RecoveryDirective::Retry,
            "The provider could not be reached in time. Check the connection and try again.",
        ),
        Some(ProviderErrorKind::Misconfiguration | ProviderErrorKind::InvalidRequest) => (
            "provider.misconfigured",
            FailureCategory::InvalidInput,
            FailureResponsibility::Caller,
            RetryDirective::CorrectInput,
            RecoveryDirective::OpenSettings,
            "The provider is not configured correctly. Review its settings.",
        ),
        None if matches!(error, agena_runtime_provider::ProviderError::Config(_)) => (
            "provider.misconfigured",
            FailureCategory::InvalidInput,
            FailureResponsibility::Caller,
            RetryDirective::CorrectInput,
            RecoveryDirective::OpenSettings,
            "The provider is not configured correctly. Review its settings.",
        ),
        _ => (
            "provider.model_discovery_failed",
            FailureCategory::DependencyUnavailable,
            FailureResponsibility::Dependency,
            RetryDirective::Backoff,
            RecoveryDirective::Retry,
            "The provider could not list models. Try again shortly.",
        ),
    };
    let failure = Failure::new(
        FailureCode::new(code),
        category,
        responsibility,
        retry,
        recovery,
        FailureImpact::RuntimeDegraded,
        UserPresentation::new(code, fallback),
    );
    tracing::warn!(
        failure_id = %failure.id,
        provider = %provider_id,
        adapter = %adapter_id,
        kind = ?kind,
        "provider model listing failed"
    );
    failure
}

pub(crate) fn resolve_adapter_default_models(
    provider_id: &str,
    resolved: &ResolvedProviderConfig,
) -> Result<std::collections::BTreeMap<String, String>, ConfigError> {
    let mut defaults = std::collections::BTreeMap::new();
    for adapter_id in resolved
        .adapters
        .iter()
        .filter(|(_, adapter)| adapter.enabled)
        .map(|(adapter_id, _)| adapter_id)
    {
        let default_model = resolved
            .models
            .iter()
            .filter(|(route, config)| {
                config.enabled
                    && parse_adapter_model_ref(provider_id, route)
                        .ok()
                        .is_some_and(|(route_adapter_id, _)| route_adapter_id == *adapter_id)
            })
            .find_map(|(route, _)| {
                parse_adapter_model_ref(provider_id, route)
                    .ok()
                    .map(|(_, model_id)| model_id)
            })
            .unwrap_or_else(|| LIST_MODELS_DEFAULT_MODEL_ID.to_owned());
        defaults.insert(adapter_id.clone(), default_model);
    }

    Ok(defaults)
}

pub(crate) fn resolved_adapter_models_base_url(
    provider_id: &str,
    auth: &ProviderAuthConfig,
    definition: &ProviderAdapterDefinition,
    stored: Option<&agena_provider::AuthData>,
) -> Result<Option<String>, ConfigError> {
    if let ProviderAuthConfig::Credential(config) = auth {
        use agena_provider::CredentialIssuer::{GithubCopilot, OpenaiChatgpt};
        match config.issuer() {
            OpenaiChatgpt
                if matches!(definition, ProviderAdapterDefinition::OpenAiResponses(_)) =>
            {
                return Ok(Some(OPENAI_CODEX_BASE_URL.to_owned()));
            }
            GithubCopilot
                if matches!(
                    definition,
                    ProviderAdapterDefinition::OpenAiResponses(_)
                        | ProviderAdapterDefinition::OpenAiChatCompletions(_)
                        | ProviderAdapterDefinition::Anthropic(_)
                ) =>
            {
                return Ok(Some(copilot_connection_base(
                    stored.or_else(|| config.credential()),
                )));
            }
            _ => {}
        }
    }
    match definition {
        ProviderAdapterDefinition::OpenAiResponses(_) => match auth {
            ProviderAuthConfig::Api(api) if api.gitlab().is_some() => {
                Ok(Some(gitlab_proxy_base_url(
                    &api.gitlab().expect("guard ensures gitlab api auth"),
                    GitlabBackend::OpenAiResponses,
                )?))
            }
            ProviderAuthConfig::Credential(config) if config.gitlab().is_some() => Ok(Some(
                gitlab_credential_proxy_base_url(config, GitlabBackend::OpenAiResponses)?,
            )),
            _ => Ok(Some(resolve_http_adapter_base_url(
                provider_id,
                auth,
                HttpAdapterKind::OpenAi,
            )?)),
        },
        ProviderAdapterDefinition::OpenAiChatCompletions(_) => match auth {
            ProviderAuthConfig::Api(api) if api.gitlab().is_some() => {
                Ok(Some(gitlab_proxy_base_url(
                    &api.gitlab().expect("guard ensures gitlab api auth"),
                    GitlabBackend::OpenAiChatCompletions,
                )?))
            }
            ProviderAuthConfig::Credential(config) if config.gitlab().is_some() => Ok(Some(
                gitlab_credential_proxy_base_url(config, GitlabBackend::OpenAiChatCompletions)?,
            )),
            _ => Ok(Some(resolve_http_adapter_base_url(
                provider_id,
                auth,
                HttpAdapterKind::OpenAi,
            )?)),
        },
        ProviderAdapterDefinition::Anthropic(_) => match auth {
            ProviderAuthConfig::Api(api) if api.gitlab().is_some() => {
                Ok(Some(gitlab_proxy_base_url(
                    &api.gitlab().expect("guard ensures gitlab api auth"),
                    GitlabBackend::Anthropic,
                )?))
            }
            ProviderAuthConfig::Credential(config) if config.gitlab().is_some() => Ok(Some(
                gitlab_credential_proxy_base_url(config, GitlabBackend::Anthropic)?,
            )),
            _ => Ok(Some(resolve_http_adapter_base_url(
                provider_id,
                auth,
                HttpAdapterKind::Anthropic,
            )?)),
        },
        ProviderAdapterDefinition::Gemini(_) | ProviderAdapterDefinition::GeminiInteractions(_) => {
            Ok(Some(resolve_http_adapter_base_url(
                provider_id,
                auth,
                HttpAdapterKind::Gemini,
            )?))
        }
        ProviderAdapterDefinition::Ollama(adapter) => Ok(Some(
            adapter
                .base_url
                .clone()
                .unwrap_or_else(|| "http://localhost:11434".to_owned()),
        )),
        ProviderAdapterDefinition::Gitlab(adapter) => {
            Ok(Some(gitlab_direct_endpoints(auth, adapter).ai_gateway_url))
        }
        ProviderAdapterDefinition::AmazonBedrock(_) => match auth {
            ProviderAuthConfig::Api(api) if api.bedrock_sigv4().is_some() => Ok(Some(
                api.bedrock_sigv4()
                    .expect("guard ensures bedrock sigv4 api auth")
                    .base_url,
            )),
            _ => Ok(Some(
                provider_endpoint_root(auth, provider_id)?.0.to_owned(),
            )),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn provider_authentication_failure_points_to_provider_settings() {
        let error = agena_runtime_provider::ProviderError::ProviderClassified {
            provider: "local".to_owned(),
            message: "unauthorized".to_owned(),
            kind: agena_provider::ProviderErrorKind::Authentication,
            retryable: false,
            retry_after: None,
            should_retry: None,
        };

        let failure = adapter_models_failure("local", "openai_responses", &error);

        assert_eq!(failure.code.as_str(), "provider.authentication_rejected");
        assert_eq!(
            failure.recovery,
            agena_failure::RecoveryDirective::OpenSettings
        );
        assert!(failure.user.fallback.contains("rejected authentication"));
    }

    #[test]
    fn bedrock_preflight_covers_the_resolved_control_plane_in_each_partition() {
        use agena_runtime_config::{AmazonBedrockProviderOptions, ResolvedProviderAdapterConfig};

        for (base_url, region, control_plane) in [
            (
                "https://bedrock-runtime-fips.us-west-2.api.aws",
                "us-west-2",
                Some("https://bedrock.us-west-2.amazonaws.com"),
            ),
            (
                "https://bedrock-runtime.cn-north-1.amazonaws.com.cn",
                "cn-north-1",
                Some("https://bedrock.cn-north-1.amazonaws.com.cn"),
            ),
            (
                "https://bedrock-gateway.example.test/openai/v1",
                "us-west-2",
                None,
            ),
        ] {
            let config = ResolvedProviderConfig {
                enabled: true,
                auth: ProviderAuthConfig::Api(ProviderApiAuthConfig::BedrockSigv4 {
                    base_url: base_url.to_owned(),
                    region: region.to_owned(),
                    profile: None,
                    access_key_id: None,
                    secret_access_key: None,
                    session_token: None,
                }),
                network: Default::default(),
                models: Default::default(),
                adapters: [(
                    "bedrock".to_owned(),
                    ResolvedProviderAdapterConfig {
                        enabled: true,
                        model_discovery: Default::default(),
                        definition: ProviderAdapterDefinition::AmazonBedrock(
                            AmazonBedrockProviderOptions,
                        ),
                    },
                )]
                .into(),
            };
            let targets = provider_model_discovery_targets("bedrock", &config).unwrap();
            let expected = [Some(base_url), control_plane]
                .into_iter()
                .flatten()
                .collect::<std::collections::BTreeSet<_>>();
            assert_eq!(
                targets
                    .iter()
                    .map(String::as_str)
                    .collect::<std::collections::BTreeSet<_>>(),
                expected
            );
        }
    }
}
