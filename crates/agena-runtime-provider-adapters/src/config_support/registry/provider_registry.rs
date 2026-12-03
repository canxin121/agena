use std::{collections::BTreeMap, sync::Arc, time::Duration};

use agena_provider::{
    AdapterDialectPatch, AnthropicDialectProfile, AnthropicProfile, CapabilityFamily,
    ModelCatalogSnapshot, OpenAiDialectProfile, OpenAiProfile, ProviderHttpClientConfig,
    ProviderModelDiscoveryConfig,
};
use agena_runtime_config::{
    ConfigEnvironment, ProviderAdapterDefinition, ProviderKind, ResolvedProviderAdapterConfig,
    ResolvedProviderConfig,
};
use agena_runtime_provider::{
    AuthMethodRegistry, CatalogedModelsProvider, CredentialVault, ManagedCredential, ModelRuntime,
    MultiAdapterProvider, ProviderModelRoute, ProviderRegistry,
};

use crate::{
    ProviderError,
    auth_methods::aws_sigv4,
    provider::{
        AmazonBedrockAdapter, AmazonBedrockAdapterOptions, AnthropicAdapter,
        AnthropicAdapterOptions, GeminiAdapter, GeminiAdapterOptions, GeminiInteractionsAdapter,
        GeminiInteractionsAdapterOptions, GitlabProvider, OllamaAdapter,
        OpenAiChatCompletionsAdapter, OpenAiChatCompletionsAdapterOptions, OpenAiResponsesAdapter,
        OpenAiResponsesAdapterOptions, gitlab::GitlabBackend,
    },
};

use super::auth_resolution::{
    adapter_base, bind, configured_headers, default_model, effective_dialect, gateway_options,
    protocol_name, protocol_path, uses_gateway,
};

/// Successfully configured runtimes and the configuration errors for providers
/// that could not be built, including unavailable plugin auth methods.
pub struct ProviderRegistryBuildReport {
    pub registry: ProviderRegistry,
    pub degraded: BTreeMap<String, ProviderError>,
}

pub fn build_provider_registry_from_configs(
    providers: &BTreeMap<String, ResolvedProviderConfig>,
    catalog: Option<&ModelCatalogSnapshot>,
    auth_methods: &AuthMethodRegistry,
    vault: Arc<CredentialVault>,
    env: Arc<dyn ConfigEnvironment>,
) -> ProviderRegistryBuildReport {
    let mut report = ProviderRegistryBuildReport {
        registry: ProviderRegistry::new(),
        degraded: BTreeMap::new(),
    };
    for (provider_id, config) in providers.iter().filter(|(_, config)| config.enabled) {
        let policy = network_policy(config);
        let result =
            bind(provider_id, config, auth_methods, vault.clone()).and_then(|credential| {
                let context = AdapterBuildContext {
                    client: ProviderRegistry::build_http_client(policy)?,
                    credential,
                    vault: vault.clone(),
                    env: env.clone(),
                };
                build_provider(provider_id, config, catalog, &context)
            });
        match result {
            Ok(provider) => report
                .registry
                .register_arc_with_timeout(provider, policy.timeout),
            Err(error) => {
                report.degraded.insert(provider_id.clone(), error);
            }
        }
    }
    report
}

pub(super) struct AdapterBuildContext {
    pub(super) client: reqwest::Client,
    pub(super) credential: ManagedCredential,
    pub(super) vault: Arc<CredentialVault>,
    pub(super) env: Arc<dyn ConfigEnvironment>,
}

fn network_policy(config: &ResolvedProviderConfig) -> ProviderHttpClientConfig {
    ProviderHttpClientConfig {
        timeout: Duration::from_secs(config.network.request_timeout_secs),
        connect_timeout: Duration::from_secs(config.network.connect_timeout_secs),
    }
}

fn build_provider(
    provider_id: &str,
    config: &ResolvedProviderConfig,
    catalog: Option<&ModelCatalogSnapshot>,
    context: &AdapterBuildContext,
) -> Result<Arc<dyn ModelRuntime>, ProviderError> {
    let dialect = effective_dialect(config, &context.credential);
    let mut adapters = BTreeMap::new();
    let mut configured_only = std::collections::BTreeSet::new();
    for (&kind, adapter) in config
        .adapters
        .iter()
        .filter(|(_, adapter)| adapter.enabled)
    {
        let adapter_id = protocol_name(kind);
        if adapter.model_discovery == ProviderModelDiscoveryConfig::ConfiguredOnly {
            configured_only.insert(adapter_id.to_owned());
        }
        let provider =
            build_adapter_provider(provider_id, config, kind, adapter, &dialect, context)?;
        adapters.insert(adapter_id.to_owned(), provider);
    }
    let (default_adapter, default_model) = adapters
        .iter()
        .next()
        .map(|(id, adapter)| (id.clone(), adapter.default_model().to_string()))
        .ok_or_else(|| {
            ProviderError::Config(format!(
                "provider {provider_id} requires an enabled adapter"
            ))
        })?;
    let routes = config
        .models
        .iter()
        .filter(|((adapter, _), _)| adapters.contains_key(adapter))
        .map(|(route, config)| {
            (
                route.clone(),
                ProviderModelRoute {
                    enabled: config.enabled,
                    native_compaction: config.native_compaction,
                    compaction: config.compaction,
                    agena_tool_mode: config.agena_tools.configured_mode(),
                    provider_native_tools: Default::default(),
                    definition: config.definition.clone(),
                },
            )
        })
        .collect();
    let provider: Arc<dyn ModelRuntime> = Arc::new(MultiAdapterProvider::new(
        provider_id,
        default_adapter,
        default_model,
        adapters,
        routes,
        configured_only,
    ));
    Ok(decorate(provider, catalog))
}

pub(super) fn decorate(
    provider: Arc<dyn ModelRuntime>,
    catalog: Option<&ModelCatalogSnapshot>,
) -> Arc<dyn ModelRuntime> {
    match catalog {
        Some(snapshot) => {
            CatalogedModelsProvider::new(provider, snapshot.merged_models().into_provider_catalog())
        }
        None => provider,
    }
}

fn openai_family(
    dialect: &AdapterDialectPatch,
    configured: Option<agena_provider::ProviderCapabilityFamilyConfig>,
) -> CapabilityFamily {
    dialect
        .capability_family
        .or(configured)
        .map_or(CapabilityFamily::OpenAi, Into::into)
}

pub(super) fn models_url(
    adapter: &ProviderAdapterDefinition,
    dialect: &AdapterDialectPatch,
) -> Option<String> {
    let configured = match adapter {
        ProviderAdapterDefinition::OpenAiResponses(adapter) => &adapter.options.models_url,
        ProviderAdapterDefinition::OpenAiChatCompletions(adapter) => &adapter.options.models_url,
        ProviderAdapterDefinition::Anthropic(adapter) => &adapter.options.models_url,
        _ => &None,
    };
    configured
        .clone()
        .or_else(|| dialect.default_models_url.clone())
}

pub(super) fn build_adapter_provider(
    provider_id: &str,
    config: &ResolvedProviderConfig,
    kind: ProviderKind,
    adapter: &ResolvedProviderAdapterConfig,
    dialect: &AdapterDialectPatch,
    context: &AdapterBuildContext,
) -> Result<Arc<dyn ModelRuntime>, ProviderError> {
    let id = format!("{provider_id}::{}", protocol_name(kind));
    let model = default_model(config, kind);
    let credential = context.credential.clone();
    let client = context.client.clone();
    let rules = &dialect.request_rules;
    if uses_gateway(kind, dialect) {
        let (backend, dedicated, headers) = match &adapter.definition {
            ProviderAdapterDefinition::OpenAiResponses(adapter) => (
                Some(GitlabBackend::OpenAiResponses),
                None,
                configured_headers(adapter, &rules.static_headers),
            ),
            ProviderAdapterDefinition::OpenAiChatCompletions(adapter) => (
                Some(GitlabBackend::OpenAiChatCompletions),
                None,
                configured_headers(adapter, &rules.static_headers),
            ),
            ProviderAdapterDefinition::Anthropic(adapter) => {
                let mut headers = configured_headers(adapter, &rules.static_headers);
                if let Some(beta) = &adapter.options.extra_beta_header {
                    headers
                        .entry("anthropic-beta".into())
                        .or_insert_with(|| beta.clone());
                }
                (Some(GitlabBackend::Anthropic), None, headers)
            }
            ProviderAdapterDefinition::Gitlab(adapter) => {
                (None, Some(adapter), rules.static_headers.clone())
            }
            _ => {
                return Err(ProviderError::Config(
                    "GitLab gateway requires an OpenAI, Anthropic, or GitLab adapter".into(),
                ));
            }
        };
        let gateway = gateway_options(config, dedicated, model, headers)?;
        let mut provider = GitlabProvider::from_managed_token_with_config(
            client,
            credential,
            context.vault.clone(),
            context.env.clone(),
            gateway,
            dialect.clone(),
        )?;
        if let Some(backend) = backend {
            provider = provider.with_backend(backend);
        }
        return Ok(Arc::new(provider));
    }

    let custom_base = match &adapter.definition {
        ProviderAdapterDefinition::Ollama(adapter) => adapter.base_url.as_deref(),
        _ => None,
    };
    let base = adapter_base(kind, config, dialect, custom_base)?;
    let path = protocol_path(kind, config, dialect);
    let models_url = models_url(&adapter.definition, dialect);
    let family = |fallback| dialect.capability_family.map_or(fallback, Into::into);
    let openai_profile = match dialect.openai_profile {
        Some(OpenAiDialectProfile::GithubCopilot) => OpenAiProfile::GithubCopilot,
        _ => OpenAiProfile::Standard,
    };
    let provider: Arc<dyn ModelRuntime> = match &adapter.definition {
        ProviderAdapterDefinition::OpenAiResponses(adapter) => {
            Arc::new(OpenAiResponsesAdapter::new_managed_with_options(
                id,
                client,
                credential,
                base,
                model,
                OpenAiResponsesAdapterOptions {
                    backend: dialect
                        .openai_responses_backend
                        .unwrap_or(adapter.options.backend)
                        .into(),
                    protocol_path: path,
                    rules: rules.clone(),
                    profile: openai_profile,
                    models_url,
                    auth_header: adapter.options.auth_header.to_ascii_lowercase(),
                    auth_scheme: adapter.options.auth_scheme.clone(),
                    capability_family: openai_family(dialect, adapter.options.capability_family),
                    extra_headers: configured_headers(adapter, &rules.static_headers)
                        .into_iter()
                        .collect(),
                    top_level_prompt_cache_override: None,
                },
            ))
        }
        ProviderAdapterDefinition::OpenAiChatCompletions(adapter) => {
            Arc::new(OpenAiChatCompletionsAdapter::new_managed_with_options(
                id,
                client,
                credential,
                base,
                model,
                OpenAiChatCompletionsAdapterOptions {
                    protocol_path: path,
                    rules: rules.clone(),
                    profile: openai_profile,
                    models_url,
                    auth_header: adapter.options.auth_header.to_ascii_lowercase(),
                    auth_scheme: adapter.options.auth_scheme.clone(),
                    capability_family: openai_family(dialect, adapter.options.capability_family),
                    extra_headers: configured_headers(adapter, &rules.static_headers)
                        .into_iter()
                        .collect(),
                    top_level_prompt_cache_override: None,
                },
            ))
        }
        ProviderAdapterDefinition::Anthropic(adapter) => {
            Arc::new(AnthropicAdapter::new_managed_with_options(
                id,
                client,
                credential,
                base,
                model,
                AnthropicAdapterOptions {
                    protocol_path: path,
                    rules: rules.clone(),
                    capability_family: family(CapabilityFamily::Anthropic),
                    auth_header: adapter.options.auth_header.to_ascii_lowercase(),
                    auth_scheme: adapter.options.auth_scheme.clone(),
                    models_url,
                    messages_url: adapter.options.messages_url.clone(),
                    profile: match dialect.anthropic_profile {
                        Some(AnthropicDialectProfile::GithubCopilot) => {
                            AnthropicProfile::GithubCopilot
                        }
                        _ => AnthropicProfile::Standard,
                    },
                    extra_beta_header: adapter.options.extra_beta_header.clone(),
                    override_beta_header: adapter.options.extra_beta_header.is_some(),
                    extra_headers: configured_headers(adapter, &rules.static_headers)
                        .into_iter()
                        .collect(),
                    eager_input_streaming_override: adapter.options.eager_input_streaming,
                },
            ))
        }
        ProviderAdapterDefinition::Gemini(adapter) => Arc::new(
            GeminiAdapter::new_managed_with_options(
                client,
                credential,
                base,
                model,
                GeminiAdapterOptions {
                    protocol_path: path,
                    capability_family: family(CapabilityFamily::Gemini),
                    models_url,
                    auth_header: adapter
                        .options
                        .auth_header
                        .clone()
                        .map(|name| (name, adapter.options.auth_scheme.clone())),
                    auth_query_parameter: None,
                    extra_headers: configured_headers(adapter, &rules.static_headers)
                        .into_iter()
                        .collect(),
                    stream_mode: adapter.options.stream_mode.into(),
                    realtime_ws_url: adapter.options.realtime_ws_url.clone(),
                },
            )
            .with_live_timeout_policy(network_policy(config)),
        ),
        ProviderAdapterDefinition::GeminiInteractions(adapter) => {
            Arc::new(GeminiInteractionsAdapter::new_managed_with_options(
                id,
                client,
                credential,
                base,
                model,
                GeminiInteractionsAdapterOptions {
                    protocol_path: path,
                    capability_family: family(CapabilityFamily::Gemini),
                    models_url,
                    auth_header: adapter
                        .options
                        .auth_header
                        .clone()
                        .map(|name| (name, adapter.options.auth_scheme.clone())),
                    extra_headers: configured_headers(adapter, &rules.static_headers)
                        .into_iter()
                        .collect(),
                },
            ))
        }
        ProviderAdapterDefinition::Ollama(_) => Arc::new(OllamaAdapter::new_managed_with_options(
            id, client, credential, base, model, dialect,
        )),
        ProviderAdapterDefinition::AmazonBedrock(_) => {
            if !credential.supports_request_signing() {
                return Err(ProviderError::Config(
                    "amazon_bedrock requires a request-signing auth method".into(),
                ));
            }
            let static_aws_credentials = if credential.method_id().as_ref()
                == agena_provider::BUILTIN_AWS_SIGV4
                && let Some(id) = credential.credential_id()
            {
                context
                    .vault
                    .get_for_owner(id, credential.method_id(), None)?
                    .is_some_and(|credential| credential.payload.get("access_key_id").is_some())
            } else {
                false
            };
            Arc::new(AmazonBedrockAdapter::new_managed_with_options(
                client,
                credential,
                base,
                model,
                AmazonBedrockAdapterOptions {
                    region: aws_sigv4::region(&config.auth.config).into(),
                    capability_family: family(CapabilityFamily::Bedrock),
                    static_aws_credentials,
                    models_url,
                    extra_headers: rules.static_headers.clone(),
                },
            ))
        }
        ProviderAdapterDefinition::Gitlab(_) => {
            return Err(ProviderError::Internal(
                "GitLab adapter did not select its gateway".into(),
            ));
        }
    };
    Ok(provider)
}
