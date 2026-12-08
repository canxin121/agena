//! Provider request-route configuration shared by schema parsers and adapters.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Base URL of the Cline API.
pub const CLINE_API_BASE_URL: &str = "https://api.cline.bot";
/// OpenAI protocol path for the Cline API.
pub const CLINE_API_OPENAI_PROTOCOL_PATH: &str = "/api/v1";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default)]
/// Protocol paths used to reach a provider.
pub struct ProviderProtocolPathsConfig {
    pub openai: String,
    pub anthropic: String,
    pub gemini: String,
}

impl Default for ProviderProtocolPathsConfig {
    fn default() -> Self {
        Self {
            openai: "/v1".to_owned(),
            anthropic: "/v1".to_owned(),
            gemini: "/v1beta".to_owned(),
        }
    }
}

/// Returns the default `ProviderProtocolPathsConfig` with the OpenAI path set
/// to `CLINE_API_OPENAI_PROTOCOL_PATH`.
pub fn cline_api_protocol_paths() -> ProviderProtocolPathsConfig {
    ProviderProtocolPathsConfig {
        openai: CLINE_API_OPENAI_PROTOCOL_PATH.to_owned(),
        ..ProviderProtocolPathsConfig::default()
    }
}

/// Provider endpoint and protocol paths shared by configuration and editors.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderEndpointConfig {
    pub base_url: Option<String>,
    pub protocol_paths: ProviderProtocolPathsConfig,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
/// How adapter models are discovered (live or configured-only).
pub enum ProviderModelDiscoveryConfig {
    #[default]
    Live,
    ConfiguredOnly,
}
