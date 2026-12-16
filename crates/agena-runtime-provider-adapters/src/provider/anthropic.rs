use std::{
    collections::{BTreeMap, HashMap},
    sync::{Arc, RwLock},
};

use agena_domain::{ModelCapabilities, ModelId};
use agena_provider::{AnthropicProfile, CapabilityFamily, DialectRequestRules};

use crate::{
    ProviderError,
    provider::{
        CompletionResponse, ManagedCredential, ModelRuntime, prompt_cache, sse, utils, wire_message,
    },
};
const PROVIDER_ID: &str = "anthropic";
const ANTHROPIC_VERSION: &str = "2023-06-01";
const BETA_HEADER: &str = "anthropic-beta";
const COMPACTION_BETA: &str = "compact-2026-01-12";
const STRUCTURED_OUTPUTS_BETA: &str = "structured-outputs-2025-12-15";
const EXTENDED_CACHE_TTL_BETA: &str = "extended-cache-ttl-2025-04-11";
const FILE_API_BETA: &str = "files-api-2025-04-14";
const COMPACTION_EDIT: &str = "compact_20260112";
const FIRST_PARTY_ANTHROPIC_HOSTS: &[&str] = &["api.anthropic.com", "api-staging.anthropic.com"];
const DEFAULT_ANTHROPIC_FEATURE_BETA_HEADER: &str =
    "interleaved-thinking-2025-05-14,thinking-token-count-2026-05-13,effort-2025-11-24";
#[cfg(test)]
const DEFAULT_COPILOT_BASE_URL: &str = "https://api.githubcopilot.com";
const DEFAULT_COPILOT_ANTHROPIC_BETA_HEADER: &str = "interleaved-thinking-2025-05-14";
const ADAPTER_KIND: &str = "anthropic";

#[derive(Clone)]
/// Adapter for Anthropic.
pub struct AnthropicAdapter {
    id: String,
    client: reqwest::Client,
    api_key: ManagedCredential,
    base_url: String,
    default_model: ModelId,
    protocol_path: String,
    rules: DialectRequestRules,
    capability_family: CapabilityFamily,
    auth_header: String,
    auth_scheme: Option<String>,
    models_url: Option<String>,
    messages_url: Option<String>,
    profile: AnthropicProfile,
    extra_headers: BTreeMap<String, String>,
    eager_input_streaming_override: Option<bool>,
    discovered_capabilities: Arc<RwLock<HashMap<ModelId, ModelCapabilities>>>,
}

#[derive(Clone)]
/// Options for the Anthropic adapter.
pub struct AnthropicAdapterOptions {
    pub protocol_path: String,
    pub rules: DialectRequestRules,
    pub capability_family: CapabilityFamily,
    pub auth_header: String,
    pub auth_scheme: Option<String>,
    pub models_url: Option<String>,
    pub messages_url: Option<String>,
    pub profile: AnthropicProfile,
    pub extra_beta_header: Option<String>,
    /// Suppress the profile defaults when no extra beta tokens are supplied.
    pub override_beta_header: bool,
    pub extra_headers: HashMap<String, String>,
    pub eager_input_streaming_override: Option<bool>,
}

impl Default for AnthropicAdapterOptions {
    fn default() -> Self {
        Self {
            protocol_path: String::new(),
            rules: DialectRequestRules::default(),
            capability_family: CapabilityFamily::Anthropic,
            auth_header: "x-api-key".to_owned(),
            auth_scheme: None,
            models_url: None,
            messages_url: None,
            profile: AnthropicProfile::Standard,
            extra_beta_header: None,
            override_beta_header: false,
            extra_headers: HashMap::new(),
            eager_input_streaming_override: None,
        }
    }
}

pub(crate) mod anthropic_cache;
mod anthropic_models;
mod anthropic_requests;
mod anthropic_response;
mod anthropic_runtime;
mod anthropic_setup;
mod anthropic_stream;
mod anthropic_transport;

#[cfg(test)]
mod anthropic_tests;
