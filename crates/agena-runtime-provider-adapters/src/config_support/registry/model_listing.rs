use std::{collections::BTreeSet, sync::Arc};

use agena_domain::{AdapterId, ModelId, ProviderId};
use agena_provider::{
    AuthResolveReason, ModelCatalogSnapshot, ProviderAdapterModelsListing,
    ProviderModelDiscoveryConfig,
};
use agena_runtime_config::{
    ConfigEnvironment, ProviderAdapterDefinition, ProviderKind, ResolvedProviderConfig,
};
use agena_runtime_provider::{AuthMethodRegistry, CredentialVault, ResolvedAuthMaterial};

use crate::{
    ProviderError,
    auth_methods::{aws_sigv4, gitlab_duo},
    provider::{AmazonBedrockAdapter, authenticated},
};

use super::{
    ProviderAdapterModelsResult, ProviderAdapterModelsTarget,
    auth_resolution::{
        adapter_base, bind, effective_dialect, gateway_options, protocol_name, protocol_path,
        uses_gateway,
    },
    provider_registry::{AdapterBuildContext, build_adapter_provider, decorate, models_url},
};

/// Return configured and declared discovery targets without performing network I/O.
/// The caller can supply a resolved endpoint to include a method's dynamic route.
pub fn provider_model_discovery_targets(
    provider_id: &str,
    config: &ResolvedProviderConfig,
    auth_methods: &AuthMethodRegistry,
    vault: Arc<CredentialVault>,
    auth: Option<&ResolvedAuthMaterial>,
) -> Result<Vec<String>, ProviderError> {
    let adapters = config
        .adapters
        .iter()
        .filter(|(_, adapter)| {
            config.enabled
                && adapter.enabled
                && adapter.model_discovery != ProviderModelDiscoveryConfig::ConfiguredOnly
        })
        .collect::<Vec<_>>();
    if adapters.is_empty() {
        return Ok(Vec::new());
    }
    let credential = bind(provider_id, config, auth_methods, vault.clone())?;
    let dialect = effective_dialect(config, &credential);
    let mut targets: BTreeSet<String> = credential
        .descriptor()
        .allowed_auth_origins
        .iter()
        .cloned()
        .collect();
    let stored = credential
        .credential_id()
        .map(|id| {
            vault.get_for_owner(
                id,
                credential.method_id(),
                credential.descriptor().owner_plugin.as_deref(),
            )
        })
        .transpose()?
        .flatten();
    let enterprise_copilot = stored
        .as_ref()
        .filter(|_| credential.method_id().as_ref() == agena_provider::BUILTIN_GITHUB_COPILOT)
        .map(|stored| crate::auth_methods::github_copilot::enterprise_endpoint(&stored.payload))
        .transpose()?
        .flatten();
    let override_url = auth
        .and_then(|auth| auth.endpoint_override.as_deref())
        .or(enterprise_copilot.as_deref());

    for (&kind, adapter) in adapters {
        if uses_gateway(kind, &dialect) {
            let dedicated = match &adapter.definition {
                ProviderAdapterDefinition::Gitlab(adapter) => Some(adapter),
                _ => None,
            };
            let options =
                gateway_options(config, dedicated, "__list_models__", Default::default())?;
            let issuer = if credential.method_id().as_ref() == agena_provider::BUILTIN_GITLAB_DUO {
                stored
                    .as_ref()
                    .map(|stored| gitlab_duo::oauth_instance(&stored.payload))
                    .transpose()?
                    .flatten()
                    .map(String::from)
            } else {
                None
            };
            targets.insert(
                override_url
                    .map(str::to_owned)
                    .or(issuer)
                    .unwrap_or_else(|| {
                        if options.instance_url.is_empty() {
                            gitlab_duo::DEFAULT_INSTANCE.to_owned()
                        } else {
                            options.instance_url
                        }
                    }),
            );
            targets.insert(options.ai_gateway_url);
            continue;
        }
        let custom = match &adapter.definition {
            ProviderAdapterDefinition::Ollama(adapter) => adapter.base_url.as_deref(),
            _ => None,
        };
        let base = adapter_base(kind, config, &dialect, custom)?;
        if base.is_empty() && override_url.is_none() {
            continue;
        }
        let base = authenticated::routed_base(
            &base,
            &protocol_path(kind, config, &dialect),
            override_url,
        )?;
        if override_url.is_none()
            && let Some(models) = models_url(&adapter.definition, &dialect)
        {
            targets.insert(models);
        }
        if kind == ProviderKind::AmazonBedrock {
            let (endpoint, _) = AmazonBedrockAdapter::resolve_discovery_endpoint(
                &base,
                aws_sigv4::region(&config.auth.config),
            )?;
            targets.insert(endpoint.origin().ascii_serialization());
        }
        targets.insert(base);
    }
    Ok(targets.into_iter().collect())
}

/// Probe a saved or draft target produced by the runtime provider helpers.
pub async fn list_provider_adapter_models(
    target: &ProviderAdapterModelsTarget,
    catalog: Option<&ModelCatalogSnapshot>,
    client: reqwest::Client,
    vault: Arc<CredentialVault>,
    env: Arc<dyn ConfigEnvironment>,
) -> ProviderAdapterModelsListing {
    let config = &target.config;
    let dialect = effective_dialect(config, &target.credential);
    let context = AdapterBuildContext {
        client,
        credential: target.credential.clone(),
        vault,
        env,
    };
    let mut adapters = Vec::new();
    for (&kind, adapter) in &config.adapters {
        let adapter_id = protocol_name(kind);
        let custom_base = match &adapter.definition {
            ProviderAdapterDefinition::Ollama(adapter) => adapter.base_url.as_deref(),
            _ => None,
        };
        let gateway = uses_gateway(kind, &dialect);
        let configured_base = if gateway {
            let dedicated = match &adapter.definition {
                ProviderAdapterDefinition::Gitlab(adapter) => Some(adapter),
                _ => None,
            };
            gateway_options(config, dedicated, "__list_models__", Default::default())
                .map(|options| options.ai_gateway_url)
        } else {
            adapter_base(kind, config, &dialect, custom_base)
        };
        let mut entry = ProviderAdapterModelsResult {
            adapter_id: adapter_id.into(),
            enabled: adapter.enabled,
            resolved_base_url: configured_base
                .as_ref()
                .ok()
                .filter(|base| !base.is_empty())
                .cloned(),
            models: Vec::new(),
            failure: None,
        };
        if adapter.enabled {
            if adapter.model_discovery == ProviderModelDiscoveryConfig::ConfiguredOnly {
                entry.models = target.configured_models(adapter_id);
            } else {
                let result = async {
                    let provider = build_adapter_provider(
                        &target.provider_id,
                        config,
                        kind,
                        adapter,
                        &dialect,
                        &context,
                    )?;
                    // Live probes expose the effective route, including a method's dynamic endpoint.
                    let auth = context
                        .credential
                        .resolve_auth(false, AuthResolveReason::Initial)
                        .await?;
                    if !gateway {
                        let base = configured_base?;
                        if !base.is_empty() || auth.endpoint_override.is_some() {
                            entry.resolved_base_url = Some(authenticated::routed_base(
                                &base,
                                &protocol_path(kind, config, &dialect),
                                auth.endpoint_override.as_deref(),
                            )?);
                        }
                    }
                    let provider = decorate(provider, catalog);
                    let mut models = provider.list_models().await?;
                    let mut seen = BTreeSet::new();
                    models.retain(|model| seen.insert(model.id.clone()));
                    for model in &mut models {
                        model.provider_id = ProviderId::new(target.provider_id.as_str());
                        model.adapter_id = Some(AdapterId::new(adapter_id));
                        let catalog_id =
                            agena_provider::normalized_catalog_model_id(model.id.as_ref());
                        if model.catalog_model_id.is_none() && !catalog_id.is_empty() {
                            model.catalog_model_id = Some(ModelId::new(catalog_id));
                        }
                        let fallback = provider.model_capabilities_for_adapter(None, &model.id);
                        model.capabilities = model
                            .capabilities
                            .clone()
                            .merged_with_fallbacks_from(&fallback);
                        let fallback = provider.model_metadata_for_adapter(None, &model.id);
                        model.metadata =
                            model.metadata.clone().merged_with_fallbacks_from(&fallback);
                        if model.thinking_modes.is_empty() {
                            model.thinking_modes =
                                provider.model_thinking_modes_for_adapter(None, &model.id);
                        }
                        if model.speed_modes.is_empty() {
                            model.speed_modes =
                                provider.model_speed_modes_for_adapter(None, &model.id);
                        }
                    }
                    Ok::<_, ProviderError>(models)
                }
                .await;
                match result {
                    Ok(models) => entry.models = models,
                    Err(error) => {
                        entry.failure = Some(adapter_models_failure(
                            &target.provider_id,
                            adapter_id,
                            &error,
                        ))
                    }
                }
            }
        }
        adapters.push(entry);
    }
    adapters.sort_by(|left, right| left.adapter_id.cmp(&right.adapter_id));
    ProviderAdapterModelsListing {
        provider_id: target.provider_id.clone(),
        adapters,
    }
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
        Some(ProviderErrorKind::QuotaExceeded) => (
            "provider.quota_exceeded",
            FailureCategory::QuotaExceeded,
            FailureResponsibility::Caller,
            RetryDirective::AfterUserAction,
            RecoveryDirective::ChooseAlternative,
            "The provider quota has been reached while listing models. Check your plan or billing settings.",
        ),
        Some(ProviderErrorKind::Timeout | ProviderErrorKind::Connection) => (
            "provider.connection_failed",
            FailureCategory::Timeout,
            FailureResponsibility::Dependency,
            RetryDirective::Backoff,
            RecoveryDirective::Retry,
            "The provider could not be reached in time. Check the connection and try again.",
        ),
        Some(ProviderErrorKind::MalformedResponse | ProviderErrorKind::ToolProtocolViolation) => (
            "provider.invalid_response",
            FailureCategory::ProtocolFailure,
            FailureResponsibility::Dependency,
            RetryDirective::AfterRefresh,
            RecoveryDirective::Retry,
            "The provider returned an invalid model catalog response.",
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
