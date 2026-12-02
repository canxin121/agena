use std::collections::BTreeMap;

use crate::provider::utils::{is_protected_credential_header, same_provider_origin};
use agena_provider::draft::ProviderDraftUserAgentEdit;
use agena_provider::{
    AuthData, CLINE_API_BASE_URL, CredentialIssuer, OpenAiResponsesBackendConfig,
    ProviderCapabilityFamilyConfig, ProviderCredentialAuthConfig, ProviderGitlabApiAccessConfig,
    ProviderGitlabCredentialAuthConfig, ProviderHttpCredentialAuthConfig,
    ProviderInlineCredentialAuthConfig, ProviderProtocolPathsConfig,
    ProviderSapAiCoreCredentialAuthConfig, ProviderSecretSourceConfig, StreamTransportMode,
};

#[derive(Debug, Clone)]
/// Model probe result for one adapter.
pub struct ProviderAdapterModelsResult {
    pub adapter_id: String,
    pub enabled: bool,
    pub resolved_base_url: Option<String>,
    pub models: Vec<agena_domain::Model>,
    pub failure: Option<agena_failure::Failure>,
}

use super::{
    AmazonBedrockProviderOptions, AnthropicProviderOptions, ConfigError,
    GeminiInteractionsProviderOptions, GeminiProviderOptions, HttpProviderAdapterConfig,
    OllamaProviderOptions, OpenAiChatCompletionsProviderOptions, OpenAiResponsesProviderOptions,
    ProviderAdapterDefinition, ProviderApiAuthConfig, ProviderAuthConfig,
    ResolvedProviderAdapterConfig, ResolvedProviderConfig,
};
const DEFAULT_BEDROCK_BASE_URL: &str = "https://bedrock-runtime.us-east-1.amazonaws.com";
const DEFAULT_BEDROCK_REGION: &str = "us-east-1";

#[derive(Debug, Clone)]
/// Target of an adapter model probe.
pub struct ProviderAdapterModelsTarget {
    pub provider_id: String,
    pub auth: ProviderAuthConfig,
    pub adapters: ProviderAdapterModelProbes,
}

/// The probe plan carries the identity used to access managed credentials,
/// separately from the user-editable provider label.
#[derive(Debug, Clone)]
pub struct ProviderAdapterModelProbes {
    adapters: BTreeMap<String, ResolvedProviderAdapterConfig>,
    saved_credentials: BTreeMap<String, (String, ProviderAuthConfig)>,
    configured_models: BTreeMap<String, Vec<agena_domain::Model>>,
}

impl ProviderAdapterModelProbes {
    fn draft(adapters: BTreeMap<String, ResolvedProviderAdapterConfig>) -> Self {
        Self {
            adapters,
            saved_credentials: BTreeMap::new(),
            configured_models: BTreeMap::new(),
        }
    }

    pub fn saved_credentials(&self, adapter_id: &str) -> Option<(&str, &ProviderAuthConfig)> {
        self.saved_credentials
            .get(adapter_id)
            .map(|(id, auth)| (id.as_str(), auth))
    }

    pub fn configured_models(&self, adapter_id: &str) -> &[agena_domain::Model] {
        self.configured_models
            .get(adapter_id)
            .map(Vec::as_slice)
            .unwrap_or_default()
    }
}

impl std::ops::Deref for ProviderAdapterModelProbes {
    type Target = BTreeMap<String, ResolvedProviderAdapterConfig>;
    fn deref(&self) -> &Self::Target {
        &self.adapters
    }
}

impl std::ops::DerefMut for ProviderAdapterModelProbes {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.adapters
    }
}

impl ProviderAdapterModelsTarget {
    pub fn apply_draft_adapter_user_agents(
        &mut self,
        saved: Option<(&str, &ResolvedProviderConfig)>,
        edits: &BTreeMap<String, ProviderDraftUserAgentEdit>,
    ) {
        let saved = saved.and_then(|(id, provider)| {
            let auth = resolved_gitlab_auth(provider).ok()?;
            Some((id, provider, auth))
        });
        self.adapters.saved_credentials.clear();
        if let Some((_, _, saved_auth)) = &saved {
            inherit_gitlab_endpoints(&mut self.auth, saved_auth);
        }
        let explicit_credentials = has_explicit_credentials(&self.auth);
        for (adapter_id, adapter) in &mut self.adapters.adapters {
            let matched = saved.as_ref().and_then(|(id, provider, saved_auth)| {
                let saved_definition = &provider.adapters.get(adapter_id)?.definition;
                compatible_probe_origins(
                    &self.auth,
                    &adapter.definition,
                    saved_auth,
                    saved_definition,
                )
                .then_some((*id, saved_auth, saved_definition))
            });
            if let Some((id, saved_auth, _)) = matched
                && !explicit_credentials
            {
                let mut auth = self.auth.clone();
                inherit_saved_credential(&mut auth, saved_auth);
                self.adapters
                    .saved_credentials
                    .insert(adapter_id.clone(), (id.to_owned(), auth));
            }
            let saved_definition = matched.map(|(_, _, definition)| definition);
            let protected_header = saved_definition.and_then(adapter_auth_header);
            if let Some(saved_definition) = saved_definition {
                inherit_saved_adapter_auth(&mut adapter.definition, saved_definition);
            }
            let saved = saved_definition.and_then(HttpAdapterHeaders::from_definition);
            let edit = edits.get(adapter_id);
            match &mut adapter.definition {
                ProviderAdapterDefinition::OpenAiResponses(config) => apply_http_adapter_headers(
                    config,
                    saved,
                    edit,
                    explicit_credentials,
                    protected_header,
                ),
                ProviderAdapterDefinition::OpenAiChatCompletions(config) => {
                    apply_http_adapter_headers(
                        config,
                        saved,
                        edit,
                        explicit_credentials,
                        protected_header,
                    )
                }
                ProviderAdapterDefinition::Anthropic(config) => apply_http_adapter_headers(
                    config,
                    saved,
                    edit,
                    explicit_credentials,
                    protected_header,
                ),
                ProviderAdapterDefinition::Gemini(config) => apply_http_adapter_headers(
                    config,
                    saved,
                    edit,
                    explicit_credentials,
                    protected_header,
                ),
                ProviderAdapterDefinition::GeminiInteractions(config) => {
                    apply_http_adapter_headers(
                        config,
                        saved,
                        edit,
                        explicit_credentials,
                        protected_header,
                    )
                }
                ProviderAdapterDefinition::Ollama(_)
                | ProviderAdapterDefinition::Gitlab(_)
                | ProviderAdapterDefinition::AmazonBedrock(_) => {}
            }
        }
    }
}

fn has_explicit_credentials(auth: &ProviderAuthConfig) -> bool {
    match auth {
        ProviderAuthConfig::Api(api) => {
            api.api_key_source().is_some()
                || api
                    .gitlab()
                    .is_some_and(|config| config.access.credential().is_some())
        }
        ProviderAuthConfig::Credential(config) => config.credential().is_some(),
        ProviderAuthConfig::None => false,
    }
}

pub fn resolved_gitlab_auth(
    provider: &ResolvedProviderConfig,
) -> Result<ProviderAuthConfig, ConfigError> {
    let mut auth = provider.auth.clone();
    if let Some(endpoints) = super::provider_gitlab_endpoints(provider)
        .map_err(|error| ConfigError::Validation(error.to_string()))?
    {
        match &mut auth {
            ProviderAuthConfig::Api(ProviderApiAuthConfig::Gitlab {
                instance_url,
                ai_gateway_url,
                ..
            }) => {
                *instance_url = Some(endpoints.instance_url);
                *ai_gateway_url = Some(endpoints.ai_gateway_url);
            }
            ProviderAuthConfig::Credential(ProviderCredentialAuthConfig::Gitlab { config }) => {
                config.instance_url = Some(endpoints.instance_url);
                config.ai_gateway_url = Some(endpoints.ai_gateway_url);
            }
            _ => {}
        }
    }
    Ok(auth)
}

fn inherit_gitlab_endpoints(draft: &mut ProviderAuthConfig, saved: &ProviderAuthConfig) {
    match (draft, saved) {
        (
            ProviderAuthConfig::Api(ProviderApiAuthConfig::Gitlab {
                instance_url,
                ai_gateway_url,
                ..
            }),
            ProviderAuthConfig::Api(ProviderApiAuthConfig::Gitlab {
                instance_url: saved_instance,
                ai_gateway_url: saved_gateway,
                ..
            }),
        ) => {
            if instance_url.is_none() {
                instance_url.clone_from(saved_instance);
            }
            if ai_gateway_url.is_none() {
                ai_gateway_url.clone_from(saved_gateway);
            }
        }
        (
            ProviderAuthConfig::Credential(ProviderCredentialAuthConfig::Gitlab { config }),
            ProviderAuthConfig::Credential(ProviderCredentialAuthConfig::Gitlab { config: saved }),
        ) => {
            if config.instance_url.is_none() {
                config.instance_url.clone_from(&saved.instance_url);
            }
            if config.ai_gateway_url.is_none()
                && same_url_origin(
                    config
                        .instance_url
                        .as_deref()
                        .unwrap_or(super::GITLAB_DEFAULT_INSTANCE),
                    saved
                        .instance_url
                        .as_deref()
                        .unwrap_or(super::GITLAB_DEFAULT_INSTANCE),
                )
            {
                config.ai_gateway_url.clone_from(&saved.ai_gateway_url);
            }
        }
        _ => {}
    }
}

fn inherit_saved_credential(draft: &mut ProviderAuthConfig, saved: &ProviderAuthConfig) {
    match (draft, saved) {
        (
            ProviderAuthConfig::Api(
                ProviderApiAuthConfig::Custom { api_key, .. }
                | ProviderApiAuthConfig::ClineApi { api_key },
            ),
            ProviderAuthConfig::Api(saved),
        ) => *api_key = saved.api_key_source().cloned(),
        (
            ProviderAuthConfig::Api(ProviderApiAuthConfig::Gitlab {
                access,
                ai_gateway_headers,
                feature_flags,
                ..
            }),
            ProviderAuthConfig::Api(ProviderApiAuthConfig::Gitlab {
                access: saved_access,
                ai_gateway_headers: saved_headers,
                feature_flags: saved_flags,
                ..
            }),
        ) => {
            access.clone_from(saved_access);
            ai_gateway_headers.clone_from(saved_headers);
            feature_flags.clone_from(saved_flags);
        }
        (
            ProviderAuthConfig::Credential(ProviderCredentialAuthConfig::Gitlab { config }),
            ProviderAuthConfig::Credential(ProviderCredentialAuthConfig::Gitlab { config: saved }),
        ) => {
            config.credential.clone_from(&saved.credential);
            config
                .ai_gateway_headers
                .clone_from(&saved.ai_gateway_headers);
            config.feature_flags.clone_from(&saved.feature_flags);
        }
        (
            ProviderAuthConfig::Credential(
                ProviderCredentialAuthConfig::OpenaiChatgpt { config }
                | ProviderCredentialAuthConfig::GithubCopilot { config },
            ),
            ProviderAuthConfig::Credential(saved),
        ) => config.credential = saved.credential().cloned(),
        _ => {}
    }
}

fn same_url_origin(left: &str, right: &str) -> bool {
    url::Url::parse(left)
        .ok()
        .zip(url::Url::parse(right).ok())
        .is_some_and(|(left, right)| same_provider_origin(&left, &right))
}

/// Connection identity is checked per adapter because an explicit models URL
/// can point at a different origin from the provider's completion endpoint.
fn compatible_probe_origins(
    draft: &ProviderAuthConfig,
    draft_adapter: &ProviderAdapterDefinition,
    saved: &ProviderAuthConfig,
    saved_adapter: &ProviderAdapterDefinition,
) -> bool {
    let same_auth = match (draft, saved) {
        (ProviderAuthConfig::Api(draft), ProviderAuthConfig::Api(saved)) => {
            std::mem::discriminant(draft) == std::mem::discriminant(saved)
        }
        (ProviderAuthConfig::Credential(draft), ProviderAuthConfig::Credential(saved)) => {
            draft.issuer() == saved.issuer()
        }
        (ProviderAuthConfig::None, ProviderAuthConfig::None) => true,
        _ => false,
    };
    if !same_auth || std::mem::discriminant(draft_adapter) != std::mem::discriminant(saved_adapter)
    {
        return false;
    }
    let mut draft_urls = probe_origins(draft, draft_adapter);
    if draft_urls.is_empty() {
        return false;
    }
    let mut saved_urls = probe_origins(saved, saved_adapter);
    // A Copilot draft without a credential has no deployment override.
    if matches!(draft, ProviderAuthConfig::Credential(config)
        if config.issuer() == CredentialIssuer::GithubCopilot && config.credential().is_none())
        && let Some(saved_base) = saved_urls.first()
    {
        draft_urls[0].clone_from(saved_base);
    }
    saved_urls.retain(|url| !url.is_empty());
    draft_urls
        .iter()
        .all(|url| saved_urls.iter().any(|saved| same_url_origin(url, saved)))
}

fn probe_origins(auth: &ProviderAuthConfig, adapter: &ProviderAdapterDefinition) -> Vec<String> {
    use super::{
        COPILOT_PUBLIC_BASE_URL, GITLAB_DEFAULT_GATEWAY, GITLAB_DEFAULT_INSTANCE,
        OPENAI_CODEX_BASE_URL,
    };
    let mut urls = match auth {
        ProviderAuthConfig::Api(api) if let Some(gitlab) = api.gitlab() => vec![
            gitlab
                .instance_url
                .unwrap_or_else(|| GITLAB_DEFAULT_INSTANCE.to_owned()),
            gitlab
                .ai_gateway_url
                .unwrap_or_else(|| GITLAB_DEFAULT_GATEWAY.to_owned()),
        ],
        ProviderAuthConfig::Api(api) if api.is_cline_api() => vec![CLINE_API_BASE_URL.to_owned()],
        ProviderAuthConfig::Api(api) => api
            .custom_base_url()
            .map(ToOwned::to_owned)
            .or_else(|| api.bedrock_sigv4().map(|config| config.base_url))
            .into_iter()
            .collect(),
        ProviderAuthConfig::Credential(config) => match config.issuer() {
            CredentialIssuer::OpenaiChatgpt => vec![OPENAI_CODEX_BASE_URL.to_owned()],
            CredentialIssuer::GithubCopilot => vec![
                config
                    .credential()
                    .map(|auth| super::copilot_connection_base(Some(auth)))
                    .unwrap_or_else(|| COPILOT_PUBLIC_BASE_URL.to_owned()),
            ],
            CredentialIssuer::Gitlab => config
                .gitlab()
                .map(|gitlab| {
                    vec![
                        gitlab
                            .instance_url
                            .clone()
                            .unwrap_or_else(|| GITLAB_DEFAULT_INSTANCE.to_owned()),
                        gitlab
                            .ai_gateway_url
                            .clone()
                            .unwrap_or_else(|| GITLAB_DEFAULT_GATEWAY.to_owned()),
                    ]
                })
                .unwrap_or_default(),
            _ => config
                .base_url()
                .map(ToOwned::to_owned)
                .into_iter()
                .collect(),
        },
        ProviderAuthConfig::None => match adapter {
            ProviderAdapterDefinition::Ollama(config) => vec![
                config
                    .base_url
                    .clone()
                    .unwrap_or_else(|| "http://localhost:11434".to_owned()),
            ],
            _ => Vec::new(),
        },
    };
    let models_url = match adapter {
        ProviderAdapterDefinition::OpenAiResponses(config) => config.options.models_url.as_ref(),
        ProviderAdapterDefinition::OpenAiChatCompletions(config) => {
            config.options.models_url.as_ref()
        }
        ProviderAdapterDefinition::Anthropic(config) => config.options.models_url.as_ref(),
        _ => None,
    };
    urls.extend(models_url.cloned());
    urls
}

fn adapter_auth_header(definition: &ProviderAdapterDefinition) -> Option<&str> {
    match definition {
        ProviderAdapterDefinition::OpenAiResponses(adapter) => Some(&adapter.options.auth_header),
        ProviderAdapterDefinition::OpenAiChatCompletions(adapter) => {
            Some(&adapter.options.auth_header)
        }
        ProviderAdapterDefinition::Anthropic(adapter) => Some(&adapter.options.auth_header),
        ProviderAdapterDefinition::Gemini(adapter) => adapter.options.auth_header.as_deref(),
        ProviderAdapterDefinition::GeminiInteractions(adapter) => {
            adapter.options.auth_header.as_deref()
        }
        _ => None,
    }
}

fn inherit_saved_adapter_auth(
    target: &mut ProviderAdapterDefinition,
    saved: &ProviderAdapterDefinition,
) {
    macro_rules! copy_auth {
        ($target:expr, $saved:expr) => {
            $target
                .options
                .auth_header
                .clone_from(&$saved.options.auth_header);
            $target
                .options
                .auth_scheme
                .clone_from(&$saved.options.auth_scheme);
        };
    }
    use ProviderAdapterDefinition::*;
    match (target, saved) {
        (OpenAiResponses(target), OpenAiResponses(saved)) => {
            copy_auth!(target, saved);
        }
        (OpenAiChatCompletions(target), OpenAiChatCompletions(saved)) => {
            copy_auth!(target, saved);
        }
        (Anthropic(target), Anthropic(saved)) => {
            copy_auth!(target, saved);
        }
        (Gemini(target), Gemini(saved)) => {
            copy_auth!(target, saved);
        }
        (GeminiInteractions(target), GeminiInteractions(saved)) => {
            copy_auth!(target, saved);
        }
        _ => {}
    }
}

struct HttpAdapterHeaders<'a> {
    user_agent: Option<&'a str>,
    extra_headers: &'a BTreeMap<String, String>,
}

impl<'a> HttpAdapterHeaders<'a> {
    fn from_definition(definition: &'a ProviderAdapterDefinition) -> Option<Self> {
        fn headers<T>(config: &HttpProviderAdapterConfig<T>) -> HttpAdapterHeaders<'_> {
            HttpAdapterHeaders {
                user_agent: config.user_agent.as_deref(),
                extra_headers: &config.extra_headers,
            }
        }
        match definition {
            ProviderAdapterDefinition::OpenAiResponses(config) => Some(headers(config)),
            ProviderAdapterDefinition::OpenAiChatCompletions(config) => Some(headers(config)),
            ProviderAdapterDefinition::Anthropic(config) => Some(headers(config)),
            ProviderAdapterDefinition::Gemini(config) => Some(headers(config)),
            ProviderAdapterDefinition::GeminiInteractions(config) => Some(headers(config)),
            ProviderAdapterDefinition::Ollama(_)
            | ProviderAdapterDefinition::Gitlab(_)
            | ProviderAdapterDefinition::AmazonBedrock(_) => None,
        }
    }
}

fn apply_http_adapter_headers<T>(
    config: &mut HttpProviderAdapterConfig<T>,
    saved: Option<HttpAdapterHeaders<'_>>,
    edit: Option<&ProviderDraftUserAgentEdit>,
    explicit_credentials: bool,
    protected_header: Option<&str>,
) {
    if let Some(saved) = saved {
        config.user_agent = saved.user_agent.map(ToOwned::to_owned);
        config.extra_headers.clone_from(saved.extra_headers);
        if explicit_credentials {
            let protected = protected_header.as_slice();
            config
                .extra_headers
                .retain(|name, _| !is_protected_credential_header(name, protected));
        }
    }
    if let Some(edit) = edit {
        config.user_agent = edit.user_agent().map(ToOwned::to_owned);
    }
}

#[derive(Debug, Clone)]
/// Adapter model probes for a provider.
pub struct ProviderAdapterModelsListing {
    pub provider_id: String,
    pub adapters: Vec<super::ProviderAdapterModelsResult>,
}

pub fn draft_provider_adapter_models_target(
    provider_id: Option<&str>,
    base_url: &str,
    protocol_paths: ProviderProtocolPathsConfig,
    api_key: Option<&str>,
    api_key_env: Option<&str>,
    adapter_ids: &[String],
) -> Result<ProviderAdapterModelsTarget, ConfigError> {
    let base_url = required_trimmed(base_url, "listing adapter models requires a base URL")?;
    let adapter_ids = required_adapter_ids(
        adapter_ids,
        "draft adapter model listing requires explicit adapter_ids",
    )?;
    Ok(ProviderAdapterModelsTarget {
        provider_id: optional_trimmed(provider_id).unwrap_or("draft").to_owned(),
        auth: ProviderAuthConfig::Api(ProviderApiAuthConfig::custom(
            Some(base_url.to_owned()),
            protocol_paths,
            draft_secret_source(api_key, api_key_env),
        )),
        adapters: ProviderAdapterModelProbes::draft(default_http_adapter_model_list_adapters(
            adapter_ids.as_slice(),
        )?),
    })
}

pub fn draft_gitlab_provider_adapter_models_target(
    provider_id: Option<&str>,
    api_key: Option<&str>,
    api_key_env: Option<&str>,
    adapter_ids: &[String],
) -> Result<ProviderAdapterModelsTarget, ConfigError> {
    let adapter_ids = required_adapter_ids(
        adapter_ids,
        "draft adapter model listing requires explicit adapter_ids",
    )?;
    Ok(ProviderAdapterModelsTarget {
        provider_id: optional_trimmed(provider_id).unwrap_or("draft").to_owned(),
        auth: ProviderAuthConfig::Api(ProviderApiAuthConfig::Gitlab {
            access: match draft_secret_source(api_key, api_key_env) {
                Some(source) => ProviderGitlabApiAccessConfig::ApiKey { source },
                None if optional_trimmed(provider_id).is_some() => ProviderGitlabApiAccessConfig::Managed,
                None => return Err(ConfigError::Validation(
                    "gitlab draft adapter model listing requires an api key source or an existing provider".to_owned(),
                )),
            },
            instance_url: None,
            ai_gateway_url: None,
            ai_gateway_headers: BTreeMap::new(),
            feature_flags: BTreeMap::new(),
        }),
        adapters: ProviderAdapterModelProbes::draft(default_http_adapter_model_list_adapters(adapter_ids.as_slice())?),
    })
}

pub fn draft_cline_api_provider_adapter_models_target(
    provider_id: Option<&str>,
    api_key: Option<&str>,
    api_key_env: Option<&str>,
    adapter_ids: &[String],
) -> Result<ProviderAdapterModelsTarget, ConfigError> {
    let adapter_ids = required_adapter_ids(
        adapter_ids,
        "draft adapter model listing requires explicit adapter_ids",
    )?;
    Ok(ProviderAdapterModelsTarget {
        provider_id: optional_trimmed(provider_id).unwrap_or("draft").to_owned(),
        auth: ProviderAuthConfig::Api(ProviderApiAuthConfig::ClineApi {
            api_key: draft_secret_source(api_key, api_key_env),
        }),
        adapters: ProviderAdapterModelProbes::draft(default_http_adapter_model_list_adapters(
            adapter_ids.as_slice(),
        )?),
    })
}

pub fn draft_none_provider_adapter_models_target(
    provider_id: Option<&str>,
    adapter_ids: &[String],
) -> Result<ProviderAdapterModelsTarget, ConfigError> {
    let adapter_ids = required_adapter_ids(
        adapter_ids,
        "draft adapter model listing requires explicit adapter_ids",
    )?;
    Ok(ProviderAdapterModelsTarget {
        provider_id: optional_trimmed(provider_id).unwrap_or("draft").to_owned(),
        auth: ProviderAuthConfig::None,
        adapters: ProviderAdapterModelProbes::draft(default_adapter_model_list_adapters(
            adapter_ids.as_slice(),
            AdapterModelListDefaults::None,
        )?),
    })
}

#[allow(clippy::too_many_arguments)]
pub fn draft_credential_provider_adapter_models_target(
    provider_id: Option<&str>,
    issuer: CredentialIssuer,
    credential: Option<AuthData>,
    base_url: Option<&str>,
    protocol_paths: ProviderProtocolPathsConfig,
    service_key_env: Option<&str>,
    instance_url: Option<&str>,
    adapter_ids: &[String],
) -> Result<ProviderAdapterModelsTarget, ConfigError> {
    let adapter_ids = required_adapter_ids(
        adapter_ids,
        "draft adapter model listing requires explicit adapter_ids",
    )?;
    Ok(ProviderAdapterModelsTarget {
        provider_id: optional_trimmed(provider_id).unwrap_or("draft").to_owned(),
        auth: ProviderAuthConfig::Credential(match issuer {
            CredentialIssuer::OpenaiChatgpt => ProviderCredentialAuthConfig::OpenaiChatgpt {
                config: ProviderInlineCredentialAuthConfig { credential },
            },
            CredentialIssuer::GithubCopilot => ProviderCredentialAuthConfig::GithubCopilot {
                config: ProviderInlineCredentialAuthConfig { credential },
            },
            CredentialIssuer::Gitlab => ProviderCredentialAuthConfig::Gitlab {
                config: ProviderGitlabCredentialAuthConfig {
                    credential,
                    instance_url: optional_trimmed(instance_url).map(ToOwned::to_owned),
                    ai_gateway_url: None,
                    ai_gateway_headers: BTreeMap::new(),
                    feature_flags: BTreeMap::new(),
                },
            },
            CredentialIssuer::GoogleAdc => ProviderCredentialAuthConfig::GoogleAdc {
                config: ProviderHttpCredentialAuthConfig {
                    base_url: required_trimmed(
                        base_url.unwrap_or_default(),
                        "google_adc adapter model listing requires base_url",
                    )?
                    .to_owned(),
                    protocol_paths,
                },
            },
            CredentialIssuer::SapAiCore => ProviderCredentialAuthConfig::SapAiCore {
                config: ProviderSapAiCoreCredentialAuthConfig {
                    base_url: required_trimmed(
                        base_url.unwrap_or_default(),
                        "sap_ai_core adapter model listing requires base_url",
                    )?
                    .to_owned(),
                    protocol_paths,
                    service_key_env: required_trimmed(
                        service_key_env.unwrap_or_default(),
                        "sap_ai_core adapter model listing requires service_key_env",
                    )?
                    .to_owned(),
                },
            },
        }),
        adapters: ProviderAdapterModelProbes::draft(default_adapter_model_list_adapters(
            adapter_ids.as_slice(),
            AdapterModelListDefaults::Credential(issuer),
        )?),
    })
}

#[allow(clippy::too_many_arguments)]
pub fn draft_bedrock_sigv4_provider_adapter_models_target(
    provider_id: Option<&str>,
    base_url: Option<&str>,
    region: Option<&str>,
    profile: Option<&str>,
    access_key_id: Option<&str>,
    secret_access_key: Option<&str>,
    session_token: Option<&str>,
    adapter_ids: &[String],
) -> Result<ProviderAdapterModelsTarget, ConfigError> {
    let adapter_ids = required_adapter_ids(
        adapter_ids,
        "draft adapter model listing requires explicit adapter_ids",
    )?;
    Ok(ProviderAdapterModelsTarget {
        provider_id: optional_trimmed(provider_id).unwrap_or("draft").to_owned(),
        auth: ProviderAuthConfig::Api(ProviderApiAuthConfig::BedrockSigv4 {
            base_url: optional_trimmed(base_url)
                .unwrap_or(DEFAULT_BEDROCK_BASE_URL)
                .to_owned(),
            region: optional_trimmed(region)
                .unwrap_or(DEFAULT_BEDROCK_REGION)
                .to_owned(),
            profile: optional_trimmed(profile).map(ToOwned::to_owned),
            access_key_id: optional_trimmed(access_key_id).map(ToOwned::to_owned),
            secret_access_key: optional_trimmed(secret_access_key).map(ToOwned::to_owned),
            session_token: optional_trimmed(session_token).map(ToOwned::to_owned),
        }),
        adapters: ProviderAdapterModelProbes::draft(default_adapter_model_list_adapters(
            adapter_ids.as_slice(),
            AdapterModelListDefaults::BedrockSigv4,
        )?),
    })
}

pub fn saved_provider_adapter_models_target(
    provider_id: &str,
    resolved: &ResolvedProviderConfig,
    adapter_ids: &[String],
) -> Result<ProviderAdapterModelsTarget, ConfigError> {
    let provider_id = required_trimmed(
        provider_id,
        "provider adapter model listing requires a provider id",
    )?;
    let adapter_ids = required_adapter_ids(
        adapter_ids,
        "saved provider adapter model listing requires explicit adapter_ids",
    )?;
    let default_kind = adapter_model_list_defaults_for_auth(&resolved.auth);
    let mut adapters = BTreeMap::new();
    for adapter_id in adapter_ids {
        let adapter = match resolved.adapters.get(adapter_id.as_str()).cloned() {
            Some(adapter) => adapter,
            None => {
                let mut default_adapters = default_adapter_model_list_adapters(
                    std::slice::from_ref(&adapter_id),
                    default_kind,
                )?;
                default_adapters
                    .remove(adapter_id.as_str())
                    .ok_or_else(|| {
                        ConfigError::Validation(format!(
                            "provider {provider_id} does not define adapter `{adapter_id}`"
                        ))
                    })?
            }
        };
        adapters.insert(adapter_id, adapter);
    }

    let auth = resolved_gitlab_auth(resolved)?;
    let mut adapters = ProviderAdapterModelProbes::draft(adapters);
    for id in adapters.adapters.keys() {
        adapters
            .saved_credentials
            .insert(id.clone(), (provider_id.to_owned(), auth.clone()));
    }
    for (route, config) in &resolved.models {
        if !config.enabled {
            continue;
        }
        let (adapter, model) =
            agena_runtime_config::config::raw::parse_adapter_model_ref(provider_id, route)?;
        if !adapters.adapters.contains_key(&adapter) {
            continue;
        }
        let model = agena_domain::ModelId::new(model);
        let catalog_id = agena_provider::normalized_catalog_model_id(model.as_ref());
        let item = agena_domain::Model {
            provider_id: agena_domain::ProviderId::new(provider_id),
            adapter_id: Some(agena_domain::AdapterId::new(adapter.clone())),
            id: model,
            catalog_model_id: (!catalog_id.is_empty())
                .then(|| agena_domain::ModelId::new(catalog_id)),
            display_name: None,
            native_compaction: config.native_compaction,
            capabilities: Default::default(),
            metadata: Default::default(),
            thinking_modes: Vec::new(),
            speed_modes: BTreeMap::new(),
        };
        adapters.configured_models.entry(adapter).or_default().push(
            config
                .definition
                .apply_to_model(item, &Default::default(), &Default::default()),
        );
    }
    Ok(ProviderAdapterModelsTarget {
        provider_id: provider_id.to_owned(),
        auth,
        adapters,
    })
}

fn default_http_adapter_model_list_adapters(
    adapter_ids: &[String],
) -> Result<BTreeMap<String, ResolvedProviderAdapterConfig>, ConfigError> {
    default_adapter_model_list_adapters(adapter_ids, AdapterModelListDefaults::Api)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum AdapterModelListDefaults {
    None,
    Api,
    Credential(CredentialIssuer),
    BedrockSigv4,
}

fn adapter_model_list_defaults_for_auth(auth: &ProviderAuthConfig) -> AdapterModelListDefaults {
    match auth {
        ProviderAuthConfig::None => AdapterModelListDefaults::None,
        ProviderAuthConfig::Credential(config) => {
            AdapterModelListDefaults::Credential(config.issuer())
        }
        ProviderAuthConfig::Api(ProviderApiAuthConfig::BedrockSigv4 { .. }) => {
            AdapterModelListDefaults::BedrockSigv4
        }
        ProviderAuthConfig::Api(_) => AdapterModelListDefaults::Api,
    }
}

fn default_adapter_model_list_adapters(
    adapter_ids: &[String],
    defaults: AdapterModelListDefaults,
) -> Result<BTreeMap<String, ResolvedProviderAdapterConfig>, ConfigError> {
    let mut adapters = BTreeMap::new();
    for adapter_id in adapter_ids {
        let config = match adapter_id.as_str() {
            "openai_responses" => ResolvedProviderAdapterConfig {
                enabled: true,
                model_discovery: Default::default(),
                definition: ProviderAdapterDefinition::OpenAiResponses(HttpProviderAdapterConfig {
                    user_agent: None,
                    extra_headers: BTreeMap::new(),
                    options: OpenAiResponsesProviderOptions {
                        backend: openai_backend_for_listing(defaults),
                        models_url: None,
                        auth_header: "authorization".to_owned(),
                        auth_scheme: Some("Bearer".to_owned()),
                        capability_family: openai_capability_family_for_listing(defaults),
                    },
                }),
            },
            "openai_chat_completions" => ResolvedProviderAdapterConfig {
                enabled: true,
                model_discovery: Default::default(),
                definition: ProviderAdapterDefinition::OpenAiChatCompletions(
                    HttpProviderAdapterConfig {
                        user_agent: None,
                        extra_headers: BTreeMap::new(),
                        options: OpenAiChatCompletionsProviderOptions {
                            models_url: None,
                            auth_header: "authorization".to_owned(),
                            auth_scheme: Some("Bearer".to_owned()),
                            capability_family: openai_capability_family_for_listing(defaults),
                        },
                    },
                ),
            },
            "anthropic" => ResolvedProviderAdapterConfig {
                enabled: true,
                model_discovery: Default::default(),
                definition: ProviderAdapterDefinition::Anthropic(HttpProviderAdapterConfig {
                    user_agent: None,
                    extra_headers: BTreeMap::new(),
                    options: AnthropicProviderOptions {
                        models_url: None,
                        messages_url: None,
                        auth_header: anthropic_auth_header_for_listing(defaults).to_owned(),
                        auth_scheme: anthropic_auth_scheme_for_listing(defaults)
                            .map(ToOwned::to_owned),
                        extra_beta_header: None,
                        eager_input_streaming: None,
                    },
                }),
            },
            "gemini" => ResolvedProviderAdapterConfig {
                enabled: true,
                model_discovery: Default::default(),
                definition: ProviderAdapterDefinition::Gemini(HttpProviderAdapterConfig {
                    user_agent: None,
                    extra_headers: BTreeMap::new(),
                    options: GeminiProviderOptions {
                        auth_header: Some("x-goog-api-key".to_owned()),
                        auth_scheme: None,
                        stream_mode: StreamTransportMode::Sse,
                        realtime_ws_url: None,
                    },
                }),
            },
            "gemini_interactions" => ResolvedProviderAdapterConfig {
                enabled: true,
                model_discovery: Default::default(),
                definition: ProviderAdapterDefinition::GeminiInteractions(
                    HttpProviderAdapterConfig {
                        user_agent: None,
                        extra_headers: BTreeMap::new(),
                        options: GeminiInteractionsProviderOptions {
                            auth_header: None,
                            auth_scheme: None,
                        },
                    },
                ),
            },
            "ollama" => ResolvedProviderAdapterConfig {
                enabled: true,
                model_discovery: Default::default(),
                definition: ProviderAdapterDefinition::Ollama(OllamaProviderOptions {
                    base_url: None,
                }),
            },
            "amazon_bedrock" => ResolvedProviderAdapterConfig {
                enabled: true,
                model_discovery: Default::default(),
                definition: ProviderAdapterDefinition::AmazonBedrock(AmazonBedrockProviderOptions),
            },
            _ => {
                return Err(ConfigError::Validation(format!(
                    "adapter model listing does not support `{adapter_id}`"
                )));
            }
        };
        adapters.insert(adapter_id.clone(), config);
    }

    Ok(adapters)
}

fn openai_backend_for_listing(defaults: AdapterModelListDefaults) -> OpenAiResponsesBackendConfig {
    match defaults {
        AdapterModelListDefaults::Credential(CredentialIssuer::OpenaiChatgpt) => {
            OpenAiResponsesBackendConfig::ChatgptCodex
        }
        AdapterModelListDefaults::None
        | AdapterModelListDefaults::Api
        | AdapterModelListDefaults::Credential(_)
        | AdapterModelListDefaults::BedrockSigv4 => OpenAiResponsesBackendConfig::Api,
    }
}

fn openai_capability_family_for_listing(
    defaults: AdapterModelListDefaults,
) -> Option<ProviderCapabilityFamilyConfig> {
    match defaults {
        AdapterModelListDefaults::Credential(CredentialIssuer::GoogleAdc) => {
            Some(ProviderCapabilityFamilyConfig::Gemini)
        }
        AdapterModelListDefaults::None
        | AdapterModelListDefaults::Api
        | AdapterModelListDefaults::Credential(_)
        | AdapterModelListDefaults::BedrockSigv4 => None,
    }
}

fn anthropic_auth_header_for_listing(defaults: AdapterModelListDefaults) -> &'static str {
    match defaults {
        AdapterModelListDefaults::Credential(CredentialIssuer::GithubCopilot) => "authorization",
        AdapterModelListDefaults::None
        | AdapterModelListDefaults::Api
        | AdapterModelListDefaults::Credential(_)
        | AdapterModelListDefaults::BedrockSigv4 => "x-api-key",
    }
}

fn anthropic_auth_scheme_for_listing(defaults: AdapterModelListDefaults) -> Option<&'static str> {
    match defaults {
        AdapterModelListDefaults::Credential(CredentialIssuer::GithubCopilot) => Some("Bearer"),
        AdapterModelListDefaults::None
        | AdapterModelListDefaults::Api
        | AdapterModelListDefaults::Credential(_)
        | AdapterModelListDefaults::BedrockSigv4 => None,
    }
}

fn required_adapter_ids(adapter_ids: &[String], message: &str) -> Result<Vec<String>, ConfigError> {
    if adapter_ids.is_empty() {
        return Err(ConfigError::Validation(message.to_owned()));
    }

    let mut normalized = Vec::with_capacity(adapter_ids.len());
    for adapter_id in adapter_ids {
        let Some(adapter_id) = optional_trimmed(Some(adapter_id.as_str())) else {
            return Err(ConfigError::Validation(
                "adapter model listing adapter_ids must not contain empty values".to_owned(),
            ));
        };
        normalized.push(adapter_id.to_owned());
    }
    Ok(normalized)
}

fn optional_trimmed(value: Option<&str>) -> Option<&str> {
    value.map(str::trim).filter(|value| !value.is_empty())
}

fn draft_secret_source(
    api_key: Option<&str>,
    api_key_env: Option<&str>,
) -> Option<ProviderSecretSourceConfig> {
    optional_trimmed(api_key)
        .map(|value| ProviderSecretSourceConfig::Inline(value.to_owned()))
        .or_else(|| {
            optional_trimmed(api_key_env)
                .map(|value| ProviderSecretSourceConfig::Env(value.to_owned()))
        })
}

fn required_trimmed<'a>(value: &'a str, message: &str) -> Result<&'a str, ConfigError> {
    optional_trimmed(Some(value)).ok_or_else(|| ConfigError::Validation(message.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn draft_reuses_saved_connection_only_at_the_verified_origin() {
        let ids = ["openai_responses".to_owned()];
        let make = |uri, key| {
            draft_provider_adapter_models_target(
                Some("editable-label"),
                uri,
                ProviderProtocolPathsConfig::default(),
                key,
                None,
                &ids,
            )
            .unwrap()
        };
        let mut original = make("https://saved.example/router", Some("original-key"));
        let ProviderAdapterDefinition::OpenAiResponses(adapter) =
            &mut original.adapters.get_mut(&ids[0]).unwrap().definition
        else {
            unreachable!()
        };
        adapter.options.auth_header = "X-Vendor-Proof".to_owned();
        adapter
            .extra_headers
            .insert("X-VENDOR-PROOF".to_owned(), "saved-proof".to_owned());
        adapter
            .extra_headers
            .insert("X-Client".to_owned(), "saved-client".to_owned());
        let saved = ResolvedProviderConfig {
            enabled: true,
            auth: original.auth,
            network: Default::default(),
            adapters: original.adapters.adapters,
            models: BTreeMap::new(),
        };

        let mut matching = make("https://saved.example:443/other", None);
        matching.apply_draft_adapter_user_agents(Some(("saved-id", &saved)), &BTreeMap::new());
        assert_eq!(
            matching.adapters.saved_credentials(&ids[0]).unwrap().0,
            "saved-id"
        );

        let mut explicit = make("https://saved.example/router", Some("new-key"));
        explicit.apply_draft_adapter_user_agents(Some(("saved-id", &saved)), &BTreeMap::new());
        assert!(explicit.adapters.saved_credentials(&ids[0]).is_none());
        let ProviderAdapterDefinition::OpenAiResponses(adapter) =
            &explicit.adapters[&ids[0]].definition
        else {
            unreachable!()
        };
        assert_eq!(adapter.options.auth_header, "X-Vendor-Proof");
        assert_eq!(adapter.extra_headers["X-Client"], "saved-client");
        assert!(!adapter.extra_headers.contains_key("X-VENDOR-PROOF"));

        for origin in [
            "http://saved.example/router",
            "https://saved.example:9443/",
            "https://other.example/",
        ] {
            let mut changed = make(origin, None);
            changed.apply_draft_adapter_user_agents(Some(("saved-id", &saved)), &BTreeMap::new());
            assert!(changed.adapters.saved_credentials(&ids[0]).is_none());
            let ProviderAdapterDefinition::OpenAiResponses(adapter) =
                &changed.adapters[&ids[0]].definition
            else {
                unreachable!()
            };
            assert!(adapter.extra_headers.is_empty());
        }
    }
}
