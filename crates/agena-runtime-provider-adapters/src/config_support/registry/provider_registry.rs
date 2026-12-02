use std::{collections::HashMap, time::Duration};

use crate::provider::utils;
use agena_provider::{
    AnthropicProfile, AuthRefreshStrategy, AuthSecretSelector, CapabilityFamily,
    GitlabProviderConfig, OpenAiProfile, ProviderCapabilityFamilyConfig,
    ProviderCredentialAuthConfig, ProviderModelDiscoveryConfig,
};
use agena_runtime_provider::config_support::{
    COPILOT_PUBLIC_BASE_URL, OPENAI_CODEX_BASE_URL, resolved_gitlab_auth,
};

use super::{
    AdapterBuildContext, AmazonBedrockAdapter, AnthropicAdapter, AnthropicAdapterOptions, Arc,
    AuthData, CatalogedModelsProvider, ConfigEnvironment, ConfigError, CredentialLookup,
    GeminiAdapter, GeminiAdapterOptions, GeminiInteractionsAdapter,
    GeminiInteractionsAdapterOptions, GitlabBackend, GitlabProvider, HttpAdapterKind,
    ManagedCredential, ManagedCredentialLookup, ModelCatalogSnapshot, ModelRuntime,
    MultiAdapterProvider, OllamaAdapter, OpenAiChatCompletionsAdapter,
    OpenAiChatCompletionsAdapterOptions, OpenAiResponsesAdapter, OpenAiResponsesAdapterOptions,
    Path, ProviderAdapterDefinition, ProviderApiAuthConfig, ProviderAuthConfig, ProviderModelRoute,
    ProviderRegistry, ResolvedProviderAdapterConfig, ResolvedProviderConfig,
    api_auth_managed_credential, configured_http_adapter_headers, copilot_base_url,
    gitlab_auth_managed_credential, gitlab_credential_runtime_config, gitlab_direct_endpoints,
    gitlab_runtime_config, http_adapter_headers_without_auth, normalized_http_headers,
    openai_adapter_api_credential, openai_adapter_capability_family, parse_adapter_model_ref,
    require_provider_auth_credential, required_api_auth_credential, resolve_adapter_default_models,
    resolve_http_adapter_base_url, runtime_adapter_provider_id, static_bedrock_credentials,
    to_hash_map,
};

fn configured_models_url(
    base: &str,
    configured: Option<&str>,
) -> Result<Option<String>, ConfigError> {
    if let Some(configured) = configured {
        return Ok(Some(configured.to_owned()));
    }
    if url::Url::parse(base).is_ok_and(|url| url.query().is_some()) {
        return utils::append_provider_url_path(base, "models")
            .map(Some)
            .map_err(config_adapter_error);
    }
    Ok(None)
}

fn config_adapter_error(error: crate::ProviderError) -> ConfigError {
    ConfigError::Validation(error.to_string())
}

pub fn build_provider_registry_from_configs(
    providers: &std::collections::BTreeMap<String, ResolvedProviderConfig>,
    catalog: Option<&ModelCatalogSnapshot>,
    env: &dyn ConfigEnvironment,
    config_path: Option<&Path>,
) -> Result<ProviderRegistry, ConfigError> {
    let mut registry = ProviderRegistry::new();

    for (provider_id, resolved) in providers {
        if !resolved.enabled {
            continue;
        }

        let request_timeout = Duration::from_secs(resolved.network.request_timeout_secs);
        let client =
            ProviderRegistry::build_http_client(agena_provider::ProviderHttpClientConfig {
                timeout: request_timeout,
                connect_timeout: Duration::from_secs(resolved.network.connect_timeout_secs),
            })
            .map_err(config_adapter_error)?;
        let provider = build_provider(
            provider_id.as_ref(),
            resolved,
            client.clone(),
            env,
            catalog,
            config_path,
        )?;
        registry.register_arc_with_timeout(provider, request_timeout);
    }

    Ok(registry)
}

pub(crate) fn build_provider(
    provider_id: &str,
    resolved: &ResolvedProviderConfig,
    client: reqwest::Client,
    env: &dyn ConfigEnvironment,
    catalog: Option<&ModelCatalogSnapshot>,
    config_path: Option<&Path>,
) -> Result<Arc<dyn ModelRuntime>, ConfigError> {
    let auth = resolved_gitlab_auth(resolved)?;
    let adapter_defaults = resolve_adapter_default_models(provider_id, resolved)?;
    let adapters = resolved
        .adapters
        .iter()
        .filter(|(_, adapter)| adapter.enabled)
        .map(|(adapter_id, adapter)| {
            Ok((
                adapter_id.clone(),
                build_adapter_provider(
                    provider_id,
                    adapter_id.as_ref(),
                    adapter,
                    adapter_defaults
                        .get(adapter_id.as_str())
                        .expect("adapter default should exist")
                        .as_ref(),
                    &auth,
                    AdapterBuildContext {
                        client: client.clone(),
                        credentials: CredentialLookup {
                            env,
                            managed: ManagedCredentialLookup::Unresolved(provider_id),
                        },
                        config_path,
                    },
                )?,
            ))
        })
        .collect::<Result<std::collections::BTreeMap<_, _>, ConfigError>>()?;

    let routes = resolved
        .models
        .iter()
        .filter(|(model_id, _)| {
            parse_adapter_model_ref(provider_id, model_id)
                .ok()
                .and_then(|(adapter_id, _)| resolved.adapters.get(adapter_id.as_str()))
                .map(|adapter| adapter.enabled)
                .unwrap_or(false)
        })
        .map(|(model_id, config)| {
            let (adapter_id, target_model_id) = parse_adapter_model_ref(provider_id, model_id)?;
            Ok((
                (adapter_id, target_model_id),
                ProviderModelRoute {
                    enabled: config.enabled,
                    native_compaction: config.native_compaction,
                    compaction: config.compaction,
                    agena_tool_mode: config.agena_tools.configured_mode(),
                    provider_native_tools: Default::default(),
                    definition: config.definition.clone(),
                },
            ))
        })
        .collect::<Result<std::collections::BTreeMap<_, _>, ConfigError>>()?;

    let configured_only_adapters = resolved
        .adapters
        .iter()
        .filter(|(_, adapter)| {
            adapter.enabled
                && matches!(
                    adapter.model_discovery,
                    ProviderModelDiscoveryConfig::ConfiguredOnly
                )
        })
        .map(|(adapter_id, _)| adapter_id.clone())
        .collect();

    let Some((default_adapter, default_model)) = adapter_defaults.iter().next() else {
        return Err(ConfigError::InvalidProviderConfig {
            provider_id: provider_id.to_owned(),
            message: "provider must have at least one enabled adapter".to_owned(),
        });
    };

    let provider: Arc<dyn ModelRuntime> = Arc::new(MultiAdapterProvider::new(
        provider_id,
        default_adapter.clone(),
        default_model.clone(),
        adapters,
        routes,
        configured_only_adapters,
    ));

    if let Some(provider_record) = catalog.map(|snapshot| snapshot.merged_models()) {
        Ok(CatalogedModelsProvider::new(
            provider,
            provider_record.into_provider_catalog(),
        ))
    } else {
        Ok(provider)
    }
}

struct OpenAiConnection {
    credential: ManagedCredential,
    auth_data: Option<Arc<tokio::sync::Mutex<AuthData>>>,
    base_url: String,
    profile: OpenAiProfile,
    capability_family: CapabilityFamily,
}

#[allow(clippy::too_many_arguments)]
fn resolve_openai_connection(
    provider_id: &str,
    auth: &ProviderAuthConfig,
    client: reqwest::Client,
    credentials: CredentialLookup<'_>,
    config_path: Option<&Path>,
    capability_family: Option<ProviderCapabilityFamilyConfig>,
    models_url: Option<&str>,
) -> Result<OpenAiConnection, ConfigError> {
    match auth {
        ProviderAuthConfig::Api(_) => {
            let credential = openai_adapter_api_credential(
                provider_id,
                auth,
                client,
                capability_family,
                credentials,
            )?;
            Ok(OpenAiConnection {
                credential: credential.credential,
                auth_data: credential.auth_data,
                base_url: resolve_http_adapter_base_url(
                    provider_id,
                    auth,
                    HttpAdapterKind::OpenAi,
                )?,
                profile: OpenAiProfile::Standard,
                capability_family: openai_adapter_capability_family(
                    provider_id,
                    auth,
                    capability_family,
                    models_url,
                )
                .unwrap_or(CapabilityFamily::OpenAi),
            })
        }
        ProviderAuthConfig::Credential(credential_auth) => match credential_auth.issuer() {
            agena_provider::CredentialIssuer::OpenaiChatgpt => {
                let credential = require_provider_auth_credential(
                    provider_id,
                    "api_key",
                    auth,
                    AuthSecretSelector::AccessOrApiKey,
                    AuthRefreshStrategy::OpenAiOAuth,
                    credentials,
                    config_path,
                )?;
                Ok(OpenAiConnection {
                    credential: credential.credential,
                    auth_data: credential.auth_data,
                    base_url: OPENAI_CODEX_BASE_URL.to_owned(),
                    profile: OpenAiProfile::Standard,
                    capability_family: CapabilityFamily::OpenAi,
                })
            }
            agena_provider::CredentialIssuer::GithubCopilot => {
                let credential = require_provider_auth_credential(
                    provider_id,
                    "bearer_token",
                    auth,
                    AuthSecretSelector::RefreshOrAccess,
                    AuthRefreshStrategy::ReloadFromStore,
                    credentials,
                    config_path,
                )?;
                Ok(OpenAiConnection {
                    credential: credential.credential,
                    auth_data: credential.auth_data,
                    base_url: COPILOT_PUBLIC_BASE_URL.to_owned(),
                    profile: OpenAiProfile::GithubCopilot,
                    capability_family: CapabilityFamily::OpenAi,
                })
            }
            agena_provider::CredentialIssuer::GoogleAdc
            | agena_provider::CredentialIssuer::SapAiCore => {
                let credential = openai_adapter_api_credential(
                    provider_id,
                    auth,
                    client,
                    capability_family,
                    credentials,
                )?;
                Ok(OpenAiConnection {
                    credential: credential.credential,
                    auth_data: credential.auth_data,
                    base_url: resolve_http_adapter_base_url(
                        provider_id,
                        auth,
                        HttpAdapterKind::OpenAi,
                    )?,
                    profile: OpenAiProfile::Standard,
                    capability_family: openai_adapter_capability_family(
                        provider_id,
                        auth,
                        capability_family,
                        models_url,
                    )
                    .unwrap_or(CapabilityFamily::OpenAi),
                })
            }
            _ => Err(ConfigError::InvalidProviderConfig {
                provider_id: provider_id.to_owned(),
                message: "credential issuer is not supported by this OpenAI protocol adapter"
                    .to_owned(),
            }),
        },
        ProviderAuthConfig::None => Err(ConfigError::InvalidProviderConfig {
            provider_id: provider_id.to_owned(),
            message: "OpenAI protocol adapters require API or credential authentication".to_owned(),
        }),
    }
}

fn build_gitlab_routed_adapter(
    provider_id: &str,
    auth: &ProviderAuthConfig,
    context: AdapterBuildContext<'_>,
    adapter_default_model: &str,
    backend: GitlabBackend,
    extra_headers: HashMap<String, String>,
) -> Result<Arc<dyn ModelRuntime>, ConfigError> {
    let (credential, mut runtime_config) = match auth {
        ProviderAuthConfig::Credential(credential_auth) if credential_auth.gitlab().is_some() => {
            let runtime_config =
                gitlab_credential_runtime_config(credential_auth, adapter_default_model);
            let credential = require_provider_auth_credential(
                provider_id,
                "api_key",
                auth,
                AuthSecretSelector::AccessOrApiKey,
                AuthRefreshStrategy::GitlabOAuth {
                    instance_url: runtime_config.instance_url.clone(),
                },
                context.credentials,
                context.config_path,
            )?
            .credential;
            (credential, runtime_config)
        }
        ProviderAuthConfig::Api(api) if api.gitlab().is_some() => {
            let gitlab = api.gitlab().expect("guard ensures gitlab api auth");
            let runtime_config = gitlab_runtime_config(&gitlab, adapter_default_model);
            let credential = gitlab_auth_managed_credential(
                provider_id,
                auth,
                context.credentials,
                &runtime_config.instance_url,
            )?
            .credential;
            (credential, runtime_config)
        }
        _ => {
            return Err(ConfigError::InvalidProviderConfig {
                provider_id: provider_id.to_owned(),
                message: "GitLab-routed adapter requires GitLab API or credential auth".to_owned(),
            });
        }
    };
    // Merge explicit route headers over gateway headers before the GitLab transport adds defaults.
    for (name, value) in extra_headers {
        utils::insert_header_case_insensitive(&mut runtime_config.ai_gateway_headers, name, value);
    }
    let provider =
        GitlabProvider::from_managed_token_with_config(context.client, credential, runtime_config)
            .map_err(config_adapter_error)?;
    Ok(Arc::new(provider.with_backend(backend)))
}

pub(crate) fn build_adapter_provider(
    provider_id: &str,
    adapter_id: &str,
    config: &ResolvedProviderAdapterConfig,
    adapter_default_model: &str,
    auth: &ProviderAuthConfig,
    context: AdapterBuildContext<'_>,
) -> Result<Arc<dyn ModelRuntime>, ConfigError> {
    if matches!(
        auth,
        ProviderAuthConfig::Api(ProviderApiAuthConfig::Gitlab { .. })
            | ProviderAuthConfig::Credential(ProviderCredentialAuthConfig::Gitlab { .. })
    ) {
        let route = match &config.definition {
            ProviderAdapterDefinition::OpenAiResponses(adapter) => Some((
                GitlabBackend::OpenAiResponses,
                configured_http_adapter_headers(adapter),
            )),
            ProviderAdapterDefinition::OpenAiChatCompletions(adapter) => Some((
                GitlabBackend::OpenAiChatCompletions,
                configured_http_adapter_headers(adapter),
            )),
            ProviderAdapterDefinition::Anthropic(adapter) => {
                let mut headers = configured_http_adapter_headers(adapter);
                if let Some(beta) = &adapter.options.extra_beta_header {
                    utils::ensure_header_case_insensitive(&mut headers, "anthropic-beta", || {
                        beta.clone()
                    });
                }
                Some((GitlabBackend::Anthropic, headers))
            }
            _ => None,
        };
        if let Some((backend, extra_headers)) = route {
            return build_gitlab_routed_adapter(
                provider_id,
                auth,
                context,
                adapter_default_model,
                backend,
                extra_headers,
            );
        }
    }
    let AdapterBuildContext {
        client,
        credentials,
        config_path,
    } = context;
    let runtime_provider_id = runtime_adapter_provider_id(provider_id, adapter_id);
    let provider: Arc<dyn ModelRuntime> = match &config.definition {
        ProviderAdapterDefinition::Ollama(adapter) => Arc::new(OllamaAdapter::new(
            runtime_provider_id.as_str(),
            client,
            adapter
                .base_url
                .clone()
                .unwrap_or_else(|| "http://localhost:11434".to_owned()),
            adapter_default_model.to_owned(),
        )),
        ProviderAdapterDefinition::OpenAiResponses(adapter) => {
            let backend = adapter.options.backend.into();
            let connection = resolve_openai_connection(
                provider_id,
                auth,
                client.clone(),
                credentials,
                config_path,
                adapter.options.capability_family,
                adapter.options.models_url.as_deref(),
            )?;
            let models_url =
                configured_models_url(&connection.base_url, adapter.options.models_url.as_deref())?;
            Arc::new(OpenAiResponsesAdapter::new_managed_with_options(
                runtime_provider_id.as_str(),
                client,
                connection.credential,
                connection.base_url,
                adapter_default_model.to_owned(),
                OpenAiResponsesAdapterOptions {
                    backend,
                    auth_data: connection.auth_data,
                    profile: connection.profile,
                    models_url,
                    auth_header: adapter.options.auth_header.to_ascii_lowercase(),
                    auth_scheme: adapter.options.auth_scheme.clone(),
                    capability_family: connection.capability_family,
                    extra_headers: http_adapter_headers_without_auth(
                        adapter,
                        &adapter.options.auth_header,
                    ),
                    top_level_prompt_cache_override: None,
                },
            ))
        }
        ProviderAdapterDefinition::OpenAiChatCompletions(adapter) => {
            let connection = resolve_openai_connection(
                provider_id,
                auth,
                client.clone(),
                credentials,
                config_path,
                adapter.options.capability_family,
                adapter.options.models_url.as_deref(),
            )?;
            let models_url =
                configured_models_url(&connection.base_url, adapter.options.models_url.as_deref())?;
            Arc::new(OpenAiChatCompletionsAdapter::new_managed_with_options(
                runtime_provider_id.as_str(),
                client,
                connection.credential,
                connection.base_url,
                adapter_default_model.to_owned(),
                OpenAiChatCompletionsAdapterOptions {
                    auth_data: connection.auth_data,
                    profile: connection.profile,
                    models_url,
                    auth_header: adapter.options.auth_header.to_ascii_lowercase(),
                    auth_scheme: adapter.options.auth_scheme.clone(),
                    capability_family: connection.capability_family,
                    extra_headers: http_adapter_headers_without_auth(
                        adapter,
                        &adapter.options.auth_header,
                    ),
                    top_level_prompt_cache_override: None,
                },
            ))
        }
        ProviderAdapterDefinition::Anthropic(adapter) => {
            let (credential, auth_data, base_url, profile) = if matches!(
                auth,
                ProviderAuthConfig::Credential(credential_auth)
                    if credential_auth.issuer() == agena_provider::CredentialIssuer::GithubCopilot
            ) {
                let credential = require_provider_auth_credential(
                    provider_id,
                    "bearer_token",
                    auth,
                    AuthSecretSelector::RefreshOrAccess,
                    AuthRefreshStrategy::ReloadFromStore,
                    credentials,
                    config_path,
                )?;
                let base_url = copilot_base_url(credential.auth_data.as_ref(), None)
                    .unwrap_or_else(|| "https://api.githubcopilot.com".to_owned());
                (
                    credential.credential,
                    credential.auth_data,
                    base_url,
                    AnthropicProfile::GithubCopilot,
                )
            } else {
                let credential = api_auth_managed_credential(
                    provider_id,
                    "api_key",
                    auth,
                    AuthSecretSelector::AccessOrApiKey,
                    AuthRefreshStrategy::ReloadFromStore,
                    credentials,
                    true,
                )?;
                let base_url =
                    resolve_http_adapter_base_url(provider_id, auth, HttpAdapterKind::Anthropic)?;
                (
                    credential.credential,
                    None,
                    base_url,
                    AnthropicProfile::Standard,
                )
            };
            let models_url =
                configured_models_url(&base_url, adapter.options.models_url.as_deref())?;
            Arc::new(AnthropicAdapter::new_managed_with_options(
                runtime_provider_id.as_str(),
                client,
                credential,
                base_url,
                adapter_default_model.to_owned(),
                AnthropicAdapterOptions {
                    auth_data,
                    auth_header: adapter.options.auth_header.to_ascii_lowercase(),
                    auth_scheme: adapter.options.auth_scheme.clone(),
                    models_url,
                    messages_url: adapter.options.messages_url.clone(),
                    profile,
                    extra_beta_header: adapter.options.extra_beta_header.clone(),
                    override_beta_header: adapter.options.extra_beta_header.is_some(),
                    extra_headers: http_adapter_headers_without_auth(
                        adapter,
                        &adapter.options.auth_header,
                    ),
                    eager_input_streaming_override: adapter.options.eager_input_streaming,
                },
            ))
        }
        ProviderAdapterDefinition::Gemini(adapter) => {
            Arc::new(GeminiAdapter::new_managed_with_options(
                client,
                api_auth_managed_credential(
                    provider_id,
                    "api_key",
                    auth,
                    AuthSecretSelector::AccessOrApiKey,
                    AuthRefreshStrategy::ReloadFromStore,
                    credentials,
                    true,
                )?
                .credential,
                resolve_http_adapter_base_url(provider_id, auth, HttpAdapterKind::Gemini)?,
                adapter_default_model.to_owned(),
                GeminiAdapterOptions {
                    auth_header: adapter.options.auth_header.clone().map(|header| {
                        (
                            header.to_ascii_lowercase(),
                            adapter.options.auth_scheme.clone(),
                        )
                    }),
                    auth_query_parameter: None,
                    extra_headers: http_adapter_headers_without_auth(
                        adapter,
                        adapter
                            .options
                            .auth_header
                            .as_deref()
                            .unwrap_or("x-goog-api-key"),
                    ),

                    stream_mode: adapter.options.stream_mode.into(),
                    realtime_ws_url: adapter.options.realtime_ws_url.clone(),
                },
            ))
        }
        ProviderAdapterDefinition::GeminiInteractions(adapter) => {
            let credential = api_auth_managed_credential(
                provider_id,
                "api_key",
                auth,
                AuthSecretSelector::AccessOrApiKey,
                AuthRefreshStrategy::ReloadFromStore,
                credentials,
                true,
            )?
            .credential;
            Arc::new(GeminiInteractionsAdapter::new_managed_with_options(
                runtime_provider_id.as_str(),
                client,
                credential,
                resolve_http_adapter_base_url(provider_id, auth, HttpAdapterKind::Gemini)?,
                adapter_default_model.to_owned(),
                GeminiInteractionsAdapterOptions {
                    auth_header: adapter.options.auth_header.clone().map(|header| {
                        (
                            header.to_ascii_lowercase(),
                            adapter.options.auth_scheme.clone(),
                        )
                    }),
                    extra_headers: http_adapter_headers_without_auth(
                        adapter,
                        adapter
                            .options
                            .auth_header
                            .as_deref()
                            .unwrap_or("x-goog-api-key"),
                    ),
                },
            ))
        }
        ProviderAdapterDefinition::Gitlab(adapter) => {
            let auth_headers = match auth {
                ProviderAuthConfig::Api(ProviderApiAuthConfig::Gitlab {
                    ai_gateway_headers,
                    ..
                }) => normalized_http_headers(ai_gateway_headers),
                ProviderAuthConfig::Credential(ProviderCredentialAuthConfig::Gitlab { config }) => {
                    normalized_http_headers(&config.ai_gateway_headers)
                }
                _ => HashMap::new(),
            };
            let endpoints = gitlab_direct_endpoints(auth, adapter);
            let runtime_config = GitlabProviderConfig {
                instance_url: endpoints.instance_url.clone(),
                ai_gateway_url: endpoints.ai_gateway_url,
                default_model: adapter_default_model.to_owned(),
                ai_gateway_headers: utils::merged_request_headers(
                    &auth_headers,
                    &adapter.ai_gateway_headers,
                ),
                feature_flags: to_hash_map(&adapter.feature_flags),
            };
            let credential = match auth {
                ProviderAuthConfig::Api(api) => {
                    if api.gitlab().is_some() {
                        gitlab_auth_managed_credential(
                            provider_id,
                            auth,
                            credentials,
                            &endpoints.instance_url,
                        )?
                        .credential
                    } else {
                        required_api_auth_credential(provider_id, "api_key", api, credentials)?
                    }
                }
                ProviderAuthConfig::Credential(_) => {
                    require_provider_auth_credential(
                        provider_id,
                        "api_key",
                        auth,
                        AuthSecretSelector::AccessOrApiKey,
                        AuthRefreshStrategy::GitlabOAuth {
                            instance_url: endpoints.instance_url,
                        },
                        credentials,
                        config_path,
                    )?
                    .credential
                }
                _ => {
                    return Err(ConfigError::InvalidProviderConfig {
                        provider_id: provider_id.to_owned(),
                        message: "gitlab adapter requires api or credential auth".to_owned(),
                    });
                }
            };
            Arc::new(
                GitlabProvider::from_managed_token_with_config(client, credential, runtime_config)
                    .map_err(config_adapter_error)?,
            )
        }
        ProviderAdapterDefinition::AmazonBedrock(_) => Arc::new(match auth {
            ProviderAuthConfig::Api(api) if api.bedrock_sigv4().is_some() => {
                let sigv4 = api
                    .bedrock_sigv4()
                    .expect("guard ensures bedrock sigv4 api auth");
                AmazonBedrockAdapter::new_sigv4(
                    client,
                    sigv4.base_url.clone(),
                    adapter_default_model.to_owned(),
                    sigv4.region.clone(),
                    sigv4.profile.clone(),
                    static_bedrock_credentials(
                        sigv4.access_key_id.clone(),
                        sigv4.secret_access_key.clone(),
                        sigv4.session_token.clone(),
                        provider_id,
                    )?,
                )
            }
            _ => {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message: "amazon_bedrock adapter requires api subtype `bedrock_sigv4`"
                        .to_owned(),
                });
            }
        }),
    };

    Ok(provider)
}
