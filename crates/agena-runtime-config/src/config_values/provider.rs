use std::fmt;

use super::{BTreeMap, Serialize};
use crate::config::raw::ProviderKind;
use agena_provider::{
    AdapterDialectPatch, AuthMethodId, CredentialId, OpenAiResponsesBackendConfig,
    ProviderCapabilityFamilyConfig, ProviderEndpointConfig, ProviderModelDiscoveryConfig,
    ProviderModelRouteKey, ProviderNetworkConfig, ResolvedProviderModelConfig, StreamTransportMode,
    redact_auth_config_map,
};
use serde::ser::{SerializeMap, Serializer};
use serde_json::Value;

/// Authentication method, vault reference, and method-specific settings.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedProviderAuthConfig {
    pub method: AuthMethodId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub credential_id: Option<CredentialId>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub config: BTreeMap<String, Value>,
}

impl fmt::Debug for ResolvedProviderAuthConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ResolvedProviderAuthConfig")
            .field("method", &self.method)
            .field("credential_id", &self.credential_id)
            .field("config", &redact_auth_config_map(&self.config))
            .finish()
    }
}

impl ResolvedProviderAuthConfig {
    /// Returns a copy of this auth configuration with secret fields masked for display or plugin use.
    pub fn redacted(&self) -> Self {
        Self {
            method: self.method.clone(),
            credential_id: self.credential_id.clone(),
            config: redact_auth_config_map(&self.config),
        }
    }

    /// Returns the trimmed, non-empty string value for `key` in `self.config`, if present.
    pub fn config_str(&self, key: &str) -> Option<&str> {
        self.config
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
    }
}

/// Resolved configuration of one provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ResolvedProviderConfig {
    pub enabled: bool,
    pub endpoint: ProviderEndpointConfig,
    pub auth: ResolvedProviderAuthConfig,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialect: Option<AdapterDialectPatch>,
    pub network: ProviderNetworkConfig,
    pub adapters: BTreeMap<ProviderKind, ResolvedProviderAdapterConfig>,
    #[serde(
        serialize_with = "serialize_model_routes",
        skip_serializing_if = "BTreeMap::is_empty"
    )]
    pub models: BTreeMap<ProviderModelRouteKey, ResolvedProviderModelConfig>,
}

impl ResolvedProviderConfig {
    /// Returns a clone of this provider configuration with authentication secrets redacted.
    pub fn redacted(&self) -> Self {
        Self {
            auth: self.auth.redacted(),
            ..self.clone()
        }
    }
}

fn serialize_model_routes<S: Serializer>(
    models: &BTreeMap<ProviderModelRouteKey, ResolvedProviderModelConfig>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    // Resolved JSON identifies each model by its adapter/model path.
    let mut map = serializer.serialize_map(Some(models.len()))?;
    for ((adapter_id, model_id), model) in models {
        map.serialize_entry(&format!("{adapter_id}/{model_id}"), model)?;
    }
    map.end()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
/// Resolved configuration of one provider adapter.
pub struct ResolvedProviderAdapterConfig {
    pub enabled: bool,
    #[serde(skip_serializing_if = "is_default")]
    pub model_discovery: ProviderModelDiscoveryConfig,
    #[serde(flatten)]
    pub definition: ProviderAdapterDefinition,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
/// Resolved definition of a provider adapter.
pub enum ProviderAdapterDefinition {
    Ollama(OllamaProviderOptions),
    OpenAiResponses(HttpProviderAdapterConfig<OpenAiResponsesProviderOptions>),
    OpenAiChatCompletions(HttpProviderAdapterConfig<OpenAiChatCompletionsProviderOptions>),
    Anthropic(HttpProviderAdapterConfig<AnthropicProviderOptions>),
    Gemini(HttpProviderAdapterConfig<GeminiProviderOptions>),
    GeminiInteractions(HttpProviderAdapterConfig<GeminiInteractionsProviderOptions>),
    Gitlab(GitlabProviderOptions),
    AmazonBedrock(AmazonBedrockProviderOptions),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
/// Options for the Ollama adapter.
pub struct OllamaProviderOptions {
    pub base_url: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
/// Common HTTP adapter settings plus protocol-specific options.
pub struct HttpProviderAdapterConfig<T> {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    pub extra_headers: BTreeMap<String, String>,
    pub options: T,
}

impl<T: fmt::Debug> fmt::Debug for HttpProviderAdapterConfig<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpProviderAdapterConfig")
            .field("user_agent", &self.user_agent)
            .field("extra_headers", &self.extra_headers)
            .field("options", &self.options)
            .finish()
    }
}

fn is_default<T>(value: &T) -> bool
where
    T: Default + PartialEq,
{
    value == &T::default()
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
/// Options for the OpenAI Responses adapter.
pub struct OpenAiResponsesProviderOptions {
    pub backend: OpenAiResponsesBackendConfig,
    pub models_url: Option<String>,
    pub auth_header: String,
    pub auth_scheme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capability_family: Option<ProviderCapabilityFamilyConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
/// Options for the OpenAI Chat Completions adapter.
pub struct OpenAiChatCompletionsProviderOptions {
    pub models_url: Option<String>,
    pub auth_header: String,
    pub auth_scheme: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub capability_family: Option<ProviderCapabilityFamilyConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
/// Options for the Anthropic adapter.
pub struct AnthropicProviderOptions {
    pub models_url: Option<String>,
    pub messages_url: Option<String>,
    pub auth_header: String,
    pub auth_scheme: Option<String>,
    pub extra_beta_header: Option<String>,
    pub eager_input_streaming: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
/// Options for the Gemini adapter.
pub struct GeminiProviderOptions {
    pub auth_header: Option<String>,
    pub auth_scheme: Option<String>,
    pub stream_mode: StreamTransportMode,
    pub realtime_ws_url: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
/// Options for the Gemini Interactions adapter (`/interactions`).
pub struct GeminiInteractionsProviderOptions {
    pub auth_header: Option<String>,
    pub auth_scheme: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
/// Options for a simple HTTP adapter.
pub struct SimpleHttpProviderOptions {
    pub auth_header: Option<String>,
    pub auth_scheme: Option<String>,
}

#[derive(Clone, PartialEq, Eq, Serialize)]
/// Options for the GitLab adapter.
pub struct GitlabProviderOptions {
    pub instance_url: Option<String>,
    pub ai_gateway_url: Option<String>,
    pub ai_gateway_headers: BTreeMap<String, String>,
    pub feature_flags: BTreeMap<String, bool>,
}

impl fmt::Debug for GitlabProviderOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GitlabProviderOptions")
            .field("instance_url", &self.instance_url)
            .field("ai_gateway_url", &self.ai_gateway_url)
            .field("ai_gateway_headers", &self.ai_gateway_headers)
            .field("feature_flags", &self.feature_flags)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
/// Options for the Amazon Bedrock adapter (currently empty).
pub struct AmazonBedrockProviderOptions;
