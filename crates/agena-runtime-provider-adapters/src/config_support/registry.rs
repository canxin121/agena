use agena_domain::*;
#[cfg(test)]
use std::collections::BTreeMap;
use std::{
    path::Path,
    sync::{Arc, LazyLock},
};

use crate::provider::{
    AmazonBedrockAdapter, AnthropicAdapter, AnthropicAdapterOptions, CatalogedModelsProvider,
    GeminiAdapter, GeminiAdapterOptions, GeminiInteractionsAdapter,
    GeminiInteractionsAdapterOptions, GitlabProvider, ManagedCredential, ModelRuntime,
    MultiAdapterProvider, OllamaAdapter, OpenAiChatCompletionsAdapter,
    OpenAiChatCompletionsAdapterOptions, OpenAiResponsesAdapter, OpenAiResponsesAdapterOptions,
    ProviderModelRoute, ProviderRegistry, gitlab::GitlabBackend, parse_sap_ai_core_service_key,
};
use agena_provider::{
    AuthData, ModelCatalogSnapshot, ProviderProtocolPathsConfig, cline_api_protocol_paths,
};

use agena_runtime_config::{
    ConfigEnvironment, ConfigError, HttpProviderAdapterConfig, ProviderAdapterDefinition,
    ProviderApiAuthConfig, ProviderAuthConfig, ResolvedProviderAdapterConfig,
    ResolvedProviderConfig,
};

use agena_runtime_config::config::raw::parse_adapter_model_ref;
const LIST_MODELS_DEFAULT_MODEL_ID: &str = "__list_models__";
static CLINE_API_PROTOCOL_PATHS: LazyLock<ProviderProtocolPathsConfig> =
    LazyLock::new(cline_api_protocol_paths);

/// Infrastructure selected by the composition owner.
pub(crate) struct AdapterBuildContext<'a> {
    pub(crate) client: reqwest::Client,
    pub(crate) credentials: CredentialLookup<'a>,
    pub(crate) config_path: Option<&'a Path>,
}

#[derive(Debug, Clone)]
/// Model probe result for one adapter.
pub struct ProviderAdapterModelsResult {
    pub adapter_id: String,
    pub enabled: bool,
    pub resolved_base_url: Option<String>,
    pub models: Vec<Model>,
    pub failure: Option<agena_failure::Failure>,
}

mod auth_resolution;
#[cfg(test)]
mod discovery_tests;
mod model_listing;
mod provider_registry;
mod tool_connection;
#[cfg(test)]
mod tool_connection_tests;

pub use tool_connection::{ProviderToolConnection, resolve_provider_tool_connection};

pub(crate) use self::auth_resolution::*;
pub(crate) use self::model_listing::*;
pub use self::model_listing::{list_provider_adapter_models, provider_model_discovery_targets};
pub use self::provider_registry::build_provider_registry_from_configs;
pub(crate) use self::provider_registry::*;

#[cfg(test)]
struct IsolatedConfigEnvironment(std::path::PathBuf);

#[cfg(test)]
impl IsolatedConfigEnvironment {
    fn new() -> Self {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(0);
        Self(std::env::temp_dir().join(format!(
            "agena-provider-contracts-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed),
        )))
    }
}

#[cfg(test)]
impl ConfigEnvironment for IsolatedConfigEnvironment {
    fn var(&self, key: &str) -> Option<String> {
        (key == "AGENA_DATA_DIR").then(|| self.0.to_string_lossy().into_owned())
    }

    fn vars(&self) -> Vec<(String, String)> {
        vec![(
            "AGENA_DATA_DIR".to_owned(),
            self.0.to_string_lossy().into_owned(),
        )]
    }
}

#[cfg(test)]
impl Drop for IsolatedConfigEnvironment {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}
