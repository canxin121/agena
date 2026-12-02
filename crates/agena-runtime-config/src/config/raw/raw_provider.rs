use super::Merge;
use super::{
    BTreeMap, ConfigError, CredentialIssuer, HttpProviderAdapterConfig, ProviderAdapterDefinition,
    ProviderApiAuthConfig, ProviderAuthConfig, ProviderKind, ResolvedProviderAdapterConfig,
    ResolvedProviderConfig, merge_option, normalize_optional, required_string,
    strip_default_protocol_path_from_base_url, validate_configured_models,
};
use agena_provider::{
    OpenAiResponsesBackendConfig, ProviderAdapterOverlay, ProviderApiSubtype, ProviderAuthMode,
    ProviderAuthOverlay, ProviderCapabilityFamilyConfig, ProviderClientIdentityProfile,
    ProviderCredentialAuthConfig, ProviderGitlabApiAccessConfig, ProviderGitlabApiAccessOverlay,
    ProviderGitlabCredentialAuthConfig, ProviderHttpCredentialAuthConfig,
    ProviderInlineCredentialAuthConfig, ProviderModelDiscoveryConfig, ProviderNetworkConfig,
    ProviderOverlay, ProviderProtocolPathsConfig, ProviderProtocolPathsOverlay,
    ProviderSapAiCoreCredentialAuthConfig, ProviderSecretSourceConfig, ProviderSecretSourceOverlay,
    ResolvedProviderModelConfig, StreamTransportMode, is_valid_user_agent,
    supported_client_identities_for_adapter,
};
use std::str::FromStr;

pub(super) trait ProviderOverlayExt {
    fn merge_project_from(&mut self, overlay: Self);

    fn resolve(self, provider_id: String) -> Result<(String, ResolvedProviderConfig), ConfigError>;
}

impl ProviderOverlayExt for ProviderOverlay {
    fn merge_project_from(&mut self, overlay: Self) {
        merge_option(&mut self.enabled, overlay.enabled);
        if overlay.auth.is_some() {
            self.auth = overlay.auth;
        }
        if overlay.network.is_some() {
            self.network = overlay.network;
        }
        for (adapter_id, adapter) in overlay.adapters {
            match self.adapters.get_mut(&adapter_id) {
                Some(existing) => existing.merge_from(adapter),
                None => {
                    self.adapters.insert(adapter_id, adapter);
                }
            }
        }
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
            normalize_model_configs(&mut adapter_raw.models);
            validate_configured_models(
                provider_id.as_str(),
                format!("adapter `{adapter_id}`").as_str(),
                &adapter_raw.models,
            )?;
            let adapter = resolve_adapter(provider_id.as_str(), adapter_id.as_str(), adapter_raw)?;
            for (model_id, configured) in &adapter.models {
                let route_id = format!("{adapter_id}/{model_id}");
                if models.contains_key(route_id.as_str()) {
                    return Err(ConfigError::InvalidProviderConfig {
                        provider_id: provider_id.clone(),
                        message: format!("duplicate routed model `{route_id}` across adapters"),
                    });
                }
                models.insert(
                    route_id,
                    ResolvedProviderModelConfig {
                        enabled: configured.enabled,
                        native_compaction: configured.native_compaction,
                        compaction: configured.compaction,
                        agena_tools: configured.agena_tools.clone(),
                        definition: configured.definition.clone(),
                    },
                );
            }
            adapters.insert(adapter_id, adapter.config);
        }

        let auth = resolve_provider_auth(provider_id.as_str(), self.auth, adapters.values())?;
        for (adapter_id, adapter) in &adapters {
            validate_client_identity(&provider_id, adapter_id, &auth, &adapter.definition)?;
        }
        validate_provider_auth(provider_id.as_str(), &auth, adapters.values())?;
        let network = self.network.unwrap_or_default();
        let network = ProviderNetworkConfig {
            request_timeout_secs: network
                .request_timeout_secs
                .unwrap_or(ProviderNetworkConfig::default().request_timeout_secs),
            connect_timeout_secs: network
                .connect_timeout_secs
                .unwrap_or(ProviderNetworkConfig::default().connect_timeout_secs),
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
                auth,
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

const DEFAULT_SAP_AI_CORE_SERVICE_KEY_ENV: &str = "AICORE_SERVICE_KEY";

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
    raw: ProviderAdapterOverlay,
) -> Result<ResolvedAdapterWithModels, ConfigError> {
    let kind =
        ProviderKind::from_str(adapter_id).map_err(|error| ConfigError::InvalidProviderConfig {
            provider_id: provider_id.to_owned(),
            message: error.to_string(),
        })?;
    let config = resolve_adapter_config(
        provider_id,
        adapter_id,
        kind,
        raw.backend,
        raw.enabled,
        raw.model_discovery,
        raw.base_url,
        raw.models_url,
        raw.capability_family,
        raw.messages_url,
        raw.auth_header,
        raw.auth_scheme,
        raw.user_agent,
        raw.client_identity,
        raw.extra_beta_header,
        raw.eager_input_streaming,
        raw.extra_headers,
        raw.stream_mode,
        raw.realtime_ws_url,
        raw.instance_url,
        raw.ai_gateway_url,
        raw.ai_gateway_headers,
        raw.feature_flags,
    )?;
    let mut models = BTreeMap::new();
    for (model_id, configured) in raw.models {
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

#[allow(clippy::too_many_arguments)]
fn resolve_adapter_config(
    provider_id: &str,
    adapter_id: &str,
    kind: ProviderKind,
    backend: Option<OpenAiResponsesBackendConfig>,
    enabled: Option<bool>,
    model_discovery: Option<ProviderModelDiscoveryConfig>,
    base_url: Option<String>,
    models_url: Option<String>,
    capability_family: Option<ProviderCapabilityFamilyConfig>,
    messages_url: Option<String>,
    auth_header: Option<String>,
    auth_scheme: Option<String>,
    user_agent: Option<String>,
    client_identity: Option<ProviderClientIdentityProfile>,
    extra_beta_header: Option<String>,
    eager_input_streaming: Option<bool>,
    extra_headers: BTreeMap<String, String>,
    stream_mode: Option<StreamTransportMode>,
    realtime_ws_url: Option<String>,
    instance_url: Option<String>,
    ai_gateway_url: Option<String>,
    ai_gateway_headers: BTreeMap<String, String>,
    feature_flags: BTreeMap<String, bool>,
) -> Result<ResolvedProviderAdapterConfig, ConfigError> {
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
    if client_identity.is_some()
        && supported_client_identities_for_adapter(adapter_id, None, backend, capability_family)
            .is_empty()
    {
        return Err(ConfigError::InvalidProviderConfig {
            provider_id: provider_id.to_owned(),
            message: format!("adapter `{adapter_id}` does not support `client_identity`"),
        });
    }

    let definition = match kind {
        ProviderKind::Ollama => ProviderAdapterDefinition::Ollama(crate::OllamaProviderOptions {
            base_url: normalize_optional(base_url),
        }),
        ProviderKind::OpenAiResponses => {
            let backend = backend.unwrap_or_default();
            if normalize_optional(base_url.clone()).is_some() {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message:
                        "openai_responses adapter does not support `base_url`; configure provider auth endpoint instead"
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
                client_identity,
                extra_headers,
                options: crate::OpenAiResponsesProviderOptions {
                    backend,
                    models_url: normalize_optional(models_url),
                    auth_header: auth_header.unwrap_or_else(|| "authorization".to_owned()),
                    auth_scheme: normalize_optional(auth_scheme)
                        .or_else(|| Some("Bearer".to_owned())),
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
            if normalize_optional(base_url.clone()).is_some() {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message: "openai_chat_completions adapter does not support `base_url`; configure provider auth endpoint instead".to_owned(),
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
                client_identity,
                extra_headers,
                options: crate::OpenAiChatCompletionsProviderOptions {
                    models_url: normalize_optional(models_url),
                    auth_header: auth_header.unwrap_or_else(|| "authorization".to_owned()),
                    auth_scheme: normalize_optional(auth_scheme)
                        .or_else(|| Some("Bearer".to_owned())),
                    capability_family,
                },
            })
        }
        ProviderKind::Anthropic => {
            if normalize_optional(base_url.clone()).is_some() {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message:
                        "anthropic adapter does not support `base_url`; configure provider auth endpoint instead"
                            .to_owned(),
                });
            }
            ProviderAdapterDefinition::Anthropic(HttpProviderAdapterConfig {
                user_agent,
                client_identity,
                extra_headers,
                options: crate::AnthropicProviderOptions {
                    models_url: normalize_optional(models_url),
                    messages_url: normalize_optional(messages_url),
                    auth_header: auth_header.unwrap_or_else(|| "x-api-key".to_owned()),
                    auth_scheme: normalize_optional(auth_scheme),
                    extra_beta_header: normalize_optional(extra_beta_header),
                    eager_input_streaming,
                },
            })
        }
        ProviderKind::Gemini => {
            let stream_mode = stream_mode.unwrap_or(StreamTransportMode::Sse);
            let realtime_ws_url = normalize_optional(realtime_ws_url);
            if normalize_optional(base_url.clone()).is_some() {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message:
                        "gemini adapter does not support `base_url`; configure provider auth endpoint instead"
                            .to_owned(),
                });
            }
            ProviderAdapterDefinition::Gemini(HttpProviderAdapterConfig {
                user_agent,
                client_identity,
                extra_headers,
                options: crate::GeminiProviderOptions {
                    auth_header: normalize_optional(auth_header)
                        .or_else(|| Some("x-goog-api-key".to_owned())),
                    auth_scheme: normalize_optional(auth_scheme),
                    stream_mode,
                    realtime_ws_url,
                },
            })
        }
        ProviderKind::GeminiInteractions => {
            if normalize_optional(base_url.clone()).is_some() {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message:
                        "gemini_interactions adapter does not support `base_url`; configure provider auth endpoint instead"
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
                client_identity,
                extra_headers,
                options: crate::GeminiInteractionsProviderOptions {
                    auth_header: normalize_optional(auth_header),
                    auth_scheme: normalize_optional(auth_scheme),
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

fn validate_client_identity(
    provider_id: &str,
    adapter_id: &str,
    auth: &ProviderAuthConfig,
    definition: &ProviderAdapterDefinition,
) -> Result<(), ConfigError> {
    let issuer = match auth {
        ProviderAuthConfig::Credential(config) => Some(config.issuer()),
        _ => None,
    };
    let (configured, backend, capability_family) = match definition {
        ProviderAdapterDefinition::OpenAiResponses(config) => {
            (config.client_identity, Some(config.options.backend), None)
        }
        ProviderAdapterDefinition::OpenAiChatCompletions(config) => (
            config.client_identity,
            None,
            config.options.capability_family,
        ),
        ProviderAdapterDefinition::Anthropic(config) => (config.client_identity, None, None),
        ProviderAdapterDefinition::Gemini(config) => (config.client_identity, None, None),
        ProviderAdapterDefinition::GeminiInteractions(config) => {
            (config.client_identity, None, None)
        }
        _ => return Ok(()),
    };
    let supported =
        supported_client_identities_for_adapter(adapter_id, issuer, backend, capability_family);
    if let Some(profile) = configured
        && !supported.contains(&profile)
    {
        let supported = supported
            .iter()
            .map(|profile| profile.as_str())
            .collect::<Vec<_>>()
            .join(", ");
        return Err(ConfigError::InvalidProviderConfig {
            provider_id: provider_id.to_owned(),
            message: format!(
                "adapter `{adapter_id}` does not support client_identity `{}` with its auth and backend (allowed: {supported})",
                profile.as_str(),
            ),
        });
    }
    Ok(())
}

fn resolve_provider_auth<'a>(
    provider_id: &str,
    raw_auth: Option<ProviderAuthOverlay>,
    adapters: impl IntoIterator<Item = &'a ResolvedProviderAdapterConfig>,
) -> Result<ProviderAuthConfig, ConfigError> {
    let adapters = adapters.into_iter().collect::<Vec<_>>();
    let raw_auth = raw_auth.unwrap_or_default();
    let mode = raw_auth
        .mode
        .unwrap_or_else(|| infer_provider_auth_mode(&raw_auth, &adapters));
    match mode {
        ProviderAuthMode::None => Ok(ProviderAuthConfig::None),
        ProviderAuthMode::Api => resolve_api_auth(provider_id, raw_auth, &adapters),
        ProviderAuthMode::Credential => {
            let issuer = raw_auth
                .issuer
                .ok_or_else(|| ConfigError::MissingProviderField {
                    provider_id: provider_id.to_owned(),
                    field: "issuer",
                })?;
            resolve_credential_auth(provider_id, raw_auth, issuer)
        }
    }
}

fn resolve_api_auth(
    provider_id: &str,
    raw_auth: ProviderAuthOverlay,
    _adapters: &[&ResolvedProviderAdapterConfig],
) -> Result<ProviderAuthConfig, ConfigError> {
    if raw_auth.issuer.is_some() {
        return Err(ConfigError::InvalidProviderConfig {
            provider_id: provider_id.to_owned(),
            message: "auth mode `api` does not accept `issuer`; use auth mode `credential`"
                .to_owned(),
        });
    }

    let Some(subtype) = raw_auth.subtype else {
        return Err(ConfigError::MissingProviderField {
            provider_id: provider_id.to_owned(),
            field: "subtype",
        });
    };
    match subtype {
        ProviderApiSubtype::Custom => {
            if raw_auth.service_key_env.is_some()
                || raw_auth.credential.is_some()
                || raw_auth.access.is_some()
                || raw_auth.instance_url.is_some()
                || raw_auth.ai_gateway_url.is_some()
                || !raw_auth.ai_gateway_headers.is_empty()
                || !raw_auth.feature_flags.is_empty()
                || raw_auth.profile.is_some()
                || raw_auth.access_key_id.is_some()
                || raw_auth.secret_access_key.is_some()
                || raw_auth.session_token.is_some()
                || raw_auth.region.is_some()
            {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message:
                        "api subtype `custom` only accepts `base_url`, `protocol_paths`, and `api_key`"
                            .to_owned(),
                });
            }
            let has_explicit_protocol_paths = raw_auth.protocol_paths.is_some();
            let protocol_paths =
                resolve_protocol_paths(provider_id, raw_auth.protocol_paths, "protocol_paths")?;
            Ok(ProviderAuthConfig::Api(ProviderApiAuthConfig::custom(
                normalize_optional(raw_auth.base_url).map(|base_url| {
                    if has_explicit_protocol_paths {
                        base_url
                    } else {
                        strip_default_protocol_path_from_base_url(base_url)
                    }
                }),
                protocol_paths,
                raw_auth.api_key.map(resolve_secret_source),
            )))
        }
        ProviderApiSubtype::ClineApi => {
            if raw_auth.base_url.is_some()
                || raw_auth.protocol_paths.is_some()
                || raw_auth.service_key_env.is_some()
                || raw_auth.credential.is_some()
                || raw_auth.access.is_some()
                || raw_auth.instance_url.is_some()
                || raw_auth.ai_gateway_url.is_some()
                || !raw_auth.ai_gateway_headers.is_empty()
                || !raw_auth.feature_flags.is_empty()
                || raw_auth.profile.is_some()
                || raw_auth.access_key_id.is_some()
                || raw_auth.secret_access_key.is_some()
                || raw_auth.session_token.is_some()
                || raw_auth.region.is_some()
            {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message: "api subtype `cline_api` only accepts `api_key`".to_owned(),
                });
            }
            Ok(ProviderAuthConfig::Api(ProviderApiAuthConfig::ClineApi {
                api_key: raw_auth.api_key.map(resolve_secret_source),
            }))
        }
        ProviderApiSubtype::Gitlab => {
            if raw_auth.base_url.is_some()
                || raw_auth.protocol_paths.is_some()
                || raw_auth.service_key_env.is_some()
                || raw_auth.profile.is_some()
                || raw_auth.access_key_id.is_some()
                || raw_auth.secret_access_key.is_some()
                || raw_auth.session_token.is_some()
                || raw_auth.region.is_some()
            {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message: "api subtype `gitlab_api` does not accept `base_url`, `protocol_paths`, `service_key_env`, `profile`, `access_key_id`, `secret_access_key`, `session_token`, or `region`".to_owned(),
                });
            }
            if raw_auth.api_key.is_some() || raw_auth.credential.is_some() {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message:
                        "api subtype `gitlab_api` uses `access`; it does not accept top-level `api_key` or `credential`"
                            .to_owned(),
                });
            }
            let access = raw_auth
                .access
                .map(resolve_gitlab_api_access)
                .unwrap_or(ProviderGitlabApiAccessConfig::Managed);
            Ok(ProviderAuthConfig::Api(ProviderApiAuthConfig::Gitlab {
                access,
                instance_url: normalize_optional(raw_auth.instance_url),
                ai_gateway_url: normalize_optional(raw_auth.ai_gateway_url),
                ai_gateway_headers: raw_auth.ai_gateway_headers,
                feature_flags: raw_auth.feature_flags,
            }))
        }
        ProviderApiSubtype::BedrockSigv4 => {
            let access_key_id = normalize_optional(raw_auth.access_key_id);
            let secret_access_key = normalize_optional(raw_auth.secret_access_key);
            if access_key_id.is_some() ^ secret_access_key.is_some() {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message: "access_key_id and secret_access_key must be set together".to_owned(),
                });
            }
            if raw_auth.protocol_paths.is_some()
                || raw_auth.api_key.is_some()
                || raw_auth.access.is_some()
                || raw_auth.service_key_env.is_some()
                || raw_auth.credential.is_some()
                || raw_auth.instance_url.is_some()
                || raw_auth.ai_gateway_url.is_some()
                || !raw_auth.ai_gateway_headers.is_empty()
                || !raw_auth.feature_flags.is_empty()
            {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message: "api subtype `bedrock_sigv4` does not accept `protocol_paths`, `api_key`, `access`, `service_key_env`, `credential`, `instance_url`, `ai_gateway_url`, `ai_gateway_headers`, or `feature_flags`".to_owned(),
                });
            }
            Ok(ProviderAuthConfig::Api(
                ProviderApiAuthConfig::BedrockSigv4 {
                    base_url: normalize_optional(raw_auth.base_url).unwrap_or_else(|| {
                        "https://bedrock-runtime.us-east-1.amazonaws.com".to_owned()
                    }),
                    region: normalize_optional(raw_auth.region)
                        .unwrap_or_else(|| "us-east-1".to_owned()),
                    profile: normalize_optional(raw_auth.profile),
                    access_key_id,
                    secret_access_key,
                    session_token: normalize_optional(raw_auth.session_token),
                },
            ))
        }
    }
}

fn resolve_secret_source(raw: ProviderSecretSourceOverlay) -> ProviderSecretSourceConfig {
    match raw {
        ProviderSecretSourceOverlay::Inline(value) => {
            ProviderSecretSourceConfig::Inline(value.trim().to_owned())
        }
        ProviderSecretSourceOverlay::Env(value) => {
            ProviderSecretSourceConfig::Env(value.trim().to_owned())
        }
    }
}

fn resolve_gitlab_api_access(raw: ProviderGitlabApiAccessOverlay) -> ProviderGitlabApiAccessConfig {
    match raw {
        ProviderGitlabApiAccessOverlay::Managed => ProviderGitlabApiAccessConfig::Managed,
        ProviderGitlabApiAccessOverlay::ApiKey { source } => {
            ProviderGitlabApiAccessConfig::ApiKey {
                source: resolve_secret_source(source),
            }
        }
        ProviderGitlabApiAccessOverlay::Credential { credential } => {
            ProviderGitlabApiAccessConfig::Credential {
                credential: credential.for_issuer(CredentialIssuer::Gitlab),
            }
        }
    }
}

fn resolve_credential_auth(
    provider_id: &str,
    raw_auth: ProviderAuthOverlay,
    issuer: CredentialIssuer,
) -> Result<ProviderAuthConfig, ConfigError> {
    if issuer == CredentialIssuer::OpenaiChatgpt
        && raw_auth
            .credential
            .as_ref()
            .and_then(agena_provider::AuthData::issuer)
            .is_some_and(|actual| actual != issuer)
    {
        return Err(ConfigError::InvalidProviderConfig {
            provider_id: provider_id.to_owned(),
            message: "inline credential issuer does not match `openai_chatgpt` auth".to_owned(),
        });
    }
    let credential = raw_auth
        .credential
        .clone()
        .map(|credential| credential.for_issuer(issuer));
    let base_url = normalize_optional(raw_auth.base_url.clone());
    let api_key = raw_auth.api_key.as_ref().and_then(|value| {
        resolve_secret_source(value.clone())
            .inline()
            .map(ToOwned::to_owned)
    });
    let api_key_env = raw_auth.api_key.as_ref().and_then(|value| {
        resolve_secret_source(value.clone())
            .env()
            .map(ToOwned::to_owned)
    });
    let service_key_env = normalize_optional(raw_auth.service_key_env.clone());
    let instance_url = normalize_optional(raw_auth.instance_url.clone());
    let ai_gateway_url = normalize_optional(raw_auth.ai_gateway_url.clone());

    if issuer.uses_http_endpoint() {
        if api_key.is_some() || api_key_env.is_some() {
            return Err(ConfigError::InvalidProviderConfig {
                provider_id: provider_id.to_owned(),
                message: format!(
                    "credential issuer `{}` does not accept `api_key`; use auth mode `api` for direct tokens",
                    issuer_label(issuer)
                ),
            });
        }
        if credential.is_some() {
            return Err(ConfigError::InvalidProviderConfig {
                provider_id: provider_id.to_owned(),
                message: format!(
                    "credential issuer `{}` does not accept inline `credential` data",
                    issuer_label(issuer)
                ),
            });
        }
        let base_url = required_string(provider_id, "base_url", raw_auth.base_url)?;
        let protocol_paths =
            resolve_protocol_paths(provider_id, raw_auth.protocol_paths, "protocol_paths")?;
        return Ok(ProviderAuthConfig::Credential(match issuer {
            CredentialIssuer::GoogleAdc => {
                if service_key_env.is_some() {
                    return Err(ConfigError::InvalidProviderConfig {
                        provider_id: provider_id.to_owned(),
                        message: format!(
                            "credential issuer `{}` does not accept `service_key_env`",
                            issuer_label(issuer)
                        ),
                    });
                }
                ProviderCredentialAuthConfig::GoogleAdc {
                    config: ProviderHttpCredentialAuthConfig {
                        base_url,
                        protocol_paths,
                    },
                }
            }
            CredentialIssuer::SapAiCore => ProviderCredentialAuthConfig::SapAiCore {
                config: ProviderSapAiCoreCredentialAuthConfig {
                    base_url,
                    protocol_paths,
                    service_key_env: service_key_env
                        .unwrap_or_else(|| DEFAULT_SAP_AI_CORE_SERVICE_KEY_ENV.to_owned()),
                },
            },
            _ => {
                if service_key_env.is_some() {
                    return Err(ConfigError::InvalidProviderConfig {
                        provider_id: provider_id.to_owned(),
                        message: format!(
                            "credential issuer `{}` does not accept `service_key_env`",
                            issuer_label(issuer)
                        ),
                    });
                }
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message: format!(
                        "credential issuer `{}` does not support endpoint auth",
                        issuer_label(issuer)
                    ),
                });
            }
        }));
    }

    if issuer == CredentialIssuer::Gitlab {
        if base_url.is_some()
            || raw_auth.protocol_paths.is_some()
            || api_key.is_some()
            || api_key_env.is_some()
            || raw_auth.access.is_some()
            || service_key_env.is_some()
        {
            return Err(ConfigError::InvalidProviderConfig {
                provider_id: provider_id.to_owned(),
                message:
                    "credential issuer `gitlab` does not accept `base_url`, `protocol_paths`, `api_key`, `access`, or `service_key_env`"
                        .to_owned(),
            });
        }

        return Ok(ProviderAuthConfig::Credential(
            ProviderCredentialAuthConfig::Gitlab {
                config: ProviderGitlabCredentialAuthConfig {
                    credential,
                    instance_url,
                    ai_gateway_url,
                    ai_gateway_headers: raw_auth.ai_gateway_headers,
                    feature_flags: raw_auth.feature_flags,
                },
            },
        ));
    }

    if base_url.is_some()
        || raw_auth.protocol_paths.is_some()
        || api_key.is_some()
        || api_key_env.is_some()
        || raw_auth.access.is_some()
        || instance_url.is_some()
        || ai_gateway_url.is_some()
        || !raw_auth.ai_gateway_headers.is_empty()
        || !raw_auth.feature_flags.is_empty()
        || service_key_env.is_some()
    {
        return Err(ConfigError::InvalidProviderConfig {
            provider_id: provider_id.to_owned(),
            message:
                "auth mode `credential` does not accept `base_url`, `protocol_paths`, `api_key`, `access`, `instance_url`, `ai_gateway_url`, `ai_gateway_headers`, `feature_flags`, or `service_key_env` for this issuer"
                    .to_owned(),
        });
    }

    Ok(ProviderAuthConfig::Credential(match issuer {
        CredentialIssuer::OpenaiChatgpt => ProviderCredentialAuthConfig::OpenaiChatgpt {
            config: ProviderInlineCredentialAuthConfig { credential },
        },
        CredentialIssuer::GithubCopilot => ProviderCredentialAuthConfig::GithubCopilot {
            config: ProviderInlineCredentialAuthConfig { credential },
        },
        CredentialIssuer::Gitlab | CredentialIssuer::GoogleAdc | CredentialIssuer::SapAiCore => {
            return Err(ConfigError::InvalidProviderConfig {
                provider_id: provider_id.to_owned(),
                message: format!(
                    "credential issuer `{}` requires issuer-specific auth fields",
                    issuer_label(issuer)
                ),
            });
        }
    }))
}

fn resolve_protocol_paths(
    provider_id: &str,
    raw: Option<ProviderProtocolPathsOverlay>,
    field: &str,
) -> Result<ProviderProtocolPathsConfig, ConfigError> {
    let raw = raw.unwrap_or_default();
    Ok(ProviderProtocolPathsConfig {
        openai: normalize_protocol_path(
            provider_id,
            format!("{field}.openai").as_str(),
            raw.openai.unwrap_or_else(|| "/v1".to_owned()),
        )?,
        anthropic: normalize_protocol_path(
            provider_id,
            format!("{field}.anthropic").as_str(),
            raw.anthropic.unwrap_or_else(|| "/v1".to_owned()),
        )?,
        gemini: normalize_protocol_path(
            provider_id,
            format!("{field}.gemini").as_str(),
            raw.gemini.unwrap_or_else(|| "/v1beta".to_owned()),
        )?,
    })
}

fn normalize_protocol_path(
    provider_id: &str,
    field: &str,
    value: String,
) -> Result<String, ConfigError> {
    let trimmed = value.trim();
    if trimmed.is_empty() || trimmed == "/" {
        return Ok(String::new());
    }
    if trimmed.contains("://") || trimmed.contains('?') || trimmed.contains('#') {
        return Err(ConfigError::InvalidProviderConfig {
            provider_id: provider_id.to_owned(),
            message: format!("provider auth {field} must be a relative path, got `{trimmed}`"),
        });
    }
    Ok(format!("/{}", trimmed.trim_matches('/')))
}

fn infer_provider_auth_mode(
    raw_auth: &ProviderAuthOverlay,
    adapters: &[&ResolvedProviderAdapterConfig],
) -> ProviderAuthMode {
    if raw_auth.credential.is_some() || raw_auth.issuer.is_some() {
        return ProviderAuthMode::Credential;
    }
    if adapters
        .iter()
        .all(|adapter| matches!(adapter.definition, ProviderAdapterDefinition::Ollama(_)))
    {
        return ProviderAuthMode::None;
    }
    ProviderAuthMode::Api
}

fn validate_provider_auth<'a>(
    provider_id: &str,
    auth: &ProviderAuthConfig,
    adapters: impl IntoIterator<Item = &'a ResolvedProviderAdapterConfig>,
) -> Result<(), ConfigError> {
    for adapter in adapters {
        match (auth, &adapter.definition) {
            (ProviderAuthConfig::None, ProviderAdapterDefinition::Ollama(_)) => {}
            (ProviderAuthConfig::None, _) => {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message: "auth mode `none` only supports `ollama` adapters".to_owned(),
                });
            }
            (ProviderAuthConfig::Api(_), ProviderAdapterDefinition::Ollama(_)) => {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message: "api auth is not supported by `ollama` adapters".to_owned(),
                });
            }
            (ProviderAuthConfig::Api(_), ProviderAdapterDefinition::OpenAiResponses(config))
                if matches!(
                    config.options.backend,
                    OpenAiResponsesBackendConfig::ChatgptCodex
                ) =>
            {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message: "openai backend `chatgpt_codex` only supports credential auth"
                        .to_owned(),
                });
            }
            (ProviderAuthConfig::Api(api), definition) => {
                if matches!(api, ProviderApiAuthConfig::BedrockSigv4 { .. }) {
                    if !matches!(definition, ProviderAdapterDefinition::AmazonBedrock(_)) {
                        return Err(ConfigError::InvalidProviderConfig {
                            provider_id: provider_id.to_owned(),
                            message: "api subtype `bedrock_sigv4` only supports `amazon_bedrock` adapters".to_owned(),
                        });
                    }
                    continue;
                }
                if matches!(api, ProviderApiAuthConfig::Gitlab { .. }) {
                    match definition {
                        ProviderAdapterDefinition::OpenAiResponses(config)
                            if matches!(
                                config.options.backend,
                                OpenAiResponsesBackendConfig::Api
                            ) => {}
                        ProviderAdapterDefinition::OpenAiChatCompletions(_) => {}
                        ProviderAdapterDefinition::Anthropic(_)
                        | ProviderAdapterDefinition::Gitlab(_) => {}
                        ProviderAdapterDefinition::OpenAiResponses(_) => {
                            return Err(ConfigError::InvalidProviderConfig {
                                provider_id: provider_id.to_owned(),
                                message: "api subtype `gitlab` only supports `openai_responses` with backend `api`".to_owned(),
                            });
                        }
                        _ => {
                            return Err(ConfigError::InvalidProviderConfig {
                                provider_id: provider_id.to_owned(),
                                message: "api subtype `gitlab` only supports OpenAI Responses, OpenAI Chat Completions, Anthropic, or GitLab adapters".to_owned(),
                            });
                        }
                    }
                    continue;
                }
                if matches!(api, ProviderApiAuthConfig::ClineApi { .. }) {
                    match definition {
                        ProviderAdapterDefinition::OpenAiChatCompletions(_) => {}
                        _ => {
                            return Err(ConfigError::InvalidProviderConfig {
                                provider_id: provider_id.to_owned(),
                                message: "api subtype `cline_api` only supports the `openai_chat_completions` adapter".to_owned(),
                            });
                        }
                    }
                    continue;
                }
                if api_auth_requires_base_url(definition) && api.custom_base_url().is_none() {
                    let adapter_label = match definition {
                        ProviderAdapterDefinition::OpenAiResponses(_) => "openai_responses",
                        ProviderAdapterDefinition::OpenAiChatCompletions(_) => {
                            "openai_chat_completions"
                        }
                        ProviderAdapterDefinition::Anthropic(_) => "anthropic",
                        ProviderAdapterDefinition::Gemini(_) => "gemini",
                        ProviderAdapterDefinition::GeminiInteractions(_) => "gemini_interactions",
                        ProviderAdapterDefinition::Gitlab(_) => "gitlab",
                        ProviderAdapterDefinition::Ollama(_) => "ollama",
                        ProviderAdapterDefinition::AmazonBedrock(_) => "amazon_bedrock",
                    };
                    return Err(ConfigError::InvalidProviderConfig {
                        provider_id: provider_id.to_owned(),
                        message: format!(
                            "api auth requires `base_url` for `{adapter_label}` adapters"
                        ),
                    });
                }
            }
            (
                ProviderAuthConfig::Credential(config),
                ProviderAdapterDefinition::OpenAiResponses(options),
            ) => match (config.issuer(), options.options.backend) {
                (CredentialIssuer::OpenaiChatgpt, OpenAiResponsesBackendConfig::ChatgptCodex) => {}
                (CredentialIssuer::GithubCopilot, OpenAiResponsesBackendConfig::Api) => {}
                (CredentialIssuer::Gitlab, OpenAiResponsesBackendConfig::Api) => {}
                _ => {
                    return Err(ConfigError::InvalidProviderConfig {
                        provider_id: provider_id.to_owned(),
                        message: "credential issuer does not match `openai_responses` adapter requirements"
                            .to_owned(),
                    });
                }
            },
            (
                ProviderAuthConfig::Credential(config),
                ProviderAdapterDefinition::OpenAiChatCompletions(options),
            ) => match config.issuer() {
                CredentialIssuer::GithubCopilot | CredentialIssuer::Gitlab => {}
                CredentialIssuer::GoogleAdc
                    if matches!(
                        options.options.capability_family,
                        Some(ProviderCapabilityFamilyConfig::Gemini)
                    ) => {}
                CredentialIssuer::SapAiCore => {}
                _ => {
                    return Err(ConfigError::InvalidProviderConfig {
                        provider_id: provider_id.to_owned(),
                        message: "credential issuer does not match `openai_chat_completions` adapter requirements".to_owned(),
                    });
                }
            },
            (ProviderAuthConfig::Credential(config), ProviderAdapterDefinition::Anthropic(_)) => {
                if !matches!(
                    config.issuer(),
                    CredentialIssuer::GithubCopilot | CredentialIssuer::Gitlab
                ) {
                    return Err(ConfigError::InvalidProviderConfig {
                        provider_id: provider_id.to_owned(),
                        message: "credential issuer does not match `anthropic` adapter requirements; use `api` auth with a Claude Console API key for first-party Anthropic access"
                            .to_owned(),
                    });
                }
            }
            (ProviderAuthConfig::Credential(config), ProviderAdapterDefinition::Gemini(_))
                if config.issuer() == CredentialIssuer::GithubCopilot =>
            {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message: "github_copilot credential does not support `gemini` adapter; use an OpenAI protocol adapter for Copilot Gemini models"
                        .to_owned(),
                });
            }
            (ProviderAuthConfig::Credential(config), ProviderAdapterDefinition::Gitlab(_))
                if config.issuer() == CredentialIssuer::Gitlab => {}
            (ProviderAuthConfig::Credential(config), _)
                if config.issuer() == CredentialIssuer::GoogleAdc =>
            {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message:
                        "credential issuer `google_adc` only supports Vertex-style `openai_chat_completions` adapters"
                            .to_owned(),
                });
            }
            (ProviderAuthConfig::Credential(config), _)
                if config.issuer() == CredentialIssuer::SapAiCore =>
            {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message: "credential issuer `sap_ai_core` only supports `openai_chat_completions` adapters"
                        .to_owned(),
                });
            }
            (ProviderAuthConfig::Credential(_), _) => {
                return Err(ConfigError::InvalidProviderConfig {
                    provider_id: provider_id.to_owned(),
                    message: "credential auth is not supported by this adapter".to_owned(),
                });
            }
        }
    }

    Ok(())
}

fn api_auth_requires_base_url(definition: &ProviderAdapterDefinition) -> bool {
    matches!(
        definition,
        ProviderAdapterDefinition::OpenAiResponses(_)
            | ProviderAdapterDefinition::OpenAiChatCompletions(_)
            | ProviderAdapterDefinition::Anthropic(_)
            | ProviderAdapterDefinition::Gemini(_)
            | ProviderAdapterDefinition::GeminiInteractions(_)
    )
}

fn issuer_label(issuer: CredentialIssuer) -> &'static str {
    match issuer {
        CredentialIssuer::OpenaiChatgpt => "openai_chatgpt",
        CredentialIssuer::GithubCopilot => "github_copilot",
        CredentialIssuer::Gitlab => "gitlab",
        CredentialIssuer::GoogleAdc => "google_adc",
        CredentialIssuer::SapAiCore => "sap_ai_core",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn resolve_adapter(kind: &str, auth: &Value, options: Value) -> Result<Value, ConfigError> {
        let provider: ProviderOverlay = serde_json::from_value(json!({
            "auth": auth,
            "adapters": { (kind): options }
        }))
        .unwrap();
        let (_, resolved) = provider.resolve("test-provider".into())?;
        Ok(serde_json::to_value(&resolved.adapters[kind].definition).unwrap())
    }

    fn assert_invalid_field(result: Result<Value, ConfigError>, kind: &str, field: &str) {
        let ConfigError::InvalidProviderConfig {
            provider_id,
            message,
        } = result.unwrap_err()
        else {
            panic!("expected an invalid-provider configuration error for {kind}.{field}");
        };
        assert_eq!(provider_id, "test-provider");
        assert!(
            message.contains(kind) && message.contains(field),
            "{message}"
        );
    }

    #[test]
    fn client_identity_profiles_are_optional_and_match_the_adapter_and_auth() {
        let api =
            json!({"mode": "api", "subtype": "custom", "base_url": "https://gateway.example.test"});
        let chatgpt = json!({"mode": "credential", "issuer": "openai_chatgpt"});
        let adc = json!({
            "mode": "credential",
            "issuer": "google_adc",
            "base_url": "https://aiplatform.example.test"
        });
        let cases: [(_, _, _, &[_]); 8] = [
            ("openai_responses", &api, json!({}), &["agena", "codex"]),
            (
                "openai_responses",
                &chatgpt,
                json!({"backend": "chatgpt_codex"}),
                &["codex"],
            ),
            (
                "openai_chat_completions",
                &api,
                json!({}),
                &["agena", "codex"],
            ),
            (
                "openai_chat_completions",
                &api,
                json!({"capability_family": "gemini"}),
                &["agena", "codex", "gemini_cli"],
            ),
            (
                "openai_chat_completions",
                &adc,
                json!({"capability_family": "gemini"}),
                &["agena", "codex", "gemini_cli"],
            ),
            ("anthropic", &api, json!({}), &["agena", "claude_code"]),
            ("gemini", &api, json!({}), &["agena", "gemini_cli"]),
            ("gemini_interactions", &api, json!({}), &["agena"]),
        ];
        for (kind, auth, mut options, supported) in cases {
            let legacy = resolve_adapter(kind, auth, options.clone()).unwrap();
            assert!(legacy.get("client_identity").is_none(), "{kind}");
            for profile in ["agena", "codex", "claude_code", "gemini_cli"] {
                options["client_identity"] = json!(profile);
                let result = resolve_adapter(kind, auth, options.clone());
                if supported.contains(&profile) {
                    assert_eq!(result.unwrap()["client_identity"], profile, "{kind}");
                } else {
                    assert_invalid_field(result, kind, "client_identity");
                }
            }
        }

        for (auth, options) in [
            (&chatgpt, json!({"client_identity": "agena"})),
            (
                &api,
                json!({"backend": "chatgpt_codex", "client_identity": "agena"}),
            ),
        ] {
            assert_invalid_field(
                resolve_adapter("openai_responses", auth, options),
                "openai_responses",
                "client_identity",
            );
        }
        for kind in ["ollama", "gitlab", "amazon_bedrock"] {
            assert_invalid_field(
                resolve_adapter(kind, &api, json!({"client_identity": "agena"})),
                kind,
                "client_identity",
            );
        }
    }

    #[test]
    fn user_agent_is_trimmed_and_rejects_invalid_header_bytes() {
        let api =
            json!({"mode": "api", "subtype": "custom", "base_url": "https://gateway.example.test"});
        let kind = "gemini";
        let resolve = |value: &str| resolve_adapter(kind, &api, json!({"user_agent": value}));
        assert_eq!(
            resolve(" \tcustom/1.0\tteam ").unwrap()["user_agent"],
            "custom/1.0\tteam"
        );
        assert!(resolve("\t ").unwrap().get("user_agent").is_none());
        for value in [
            "agent\r\nvalue",
            "agent\nvalue",
            "agent\0value",
            "agent\u{7f}",
            "agént",
        ] {
            assert_invalid_field(resolve(value), kind, "user_agent");
        }
    }

    #[test]
    fn chatgpt_accepts_legacy_inline_oauth_and_rejects_a_different_issuer() {
        let kind = "openai_responses";
        let mut auth = json!({
            "mode": "credential",
            "issuer": "openai_chatgpt",
            "credential": {
                "type": "oauth",
                "access": "fixture-access",
                "refresh": "fixture-refresh",
                "expires_at_ms": 0
            }
        });
        let options = json!({"backend": "chatgpt_codex"});
        resolve_adapter(kind, &auth, options.clone()).unwrap();
        auth["credential"]["issuer"] = json!("openai_chatgpt");
        resolve_adapter(kind, &auth, options.clone()).unwrap();
        auth["credential"]["issuer"] = json!("github_copilot");
        let ConfigError::InvalidProviderConfig {
            provider_id,
            message,
        } = resolve_adapter(kind, &auth, options).unwrap_err()
        else {
            panic!("expected a credential issuer validation error");
        };
        assert_eq!(provider_id, "test-provider");
        assert!(message.contains("inline credential issuer") && message.contains("openai_chatgpt"));
    }
}
