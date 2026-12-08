use super::*;
use std::fmt;

use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// How a native provider tool is routed.
pub enum ProviderNativeToolRoute {
    Disabled,
    Plugin,
    ProviderHosted,
    ProviderHarness,
    ProviderConnector,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Freshness policy for native provider tools.
pub enum ProviderNativeToolFreshness {
    Auto,
    Cached,
    Live,
}

/// Provider-native tool routing for one model configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderNativeToolRoutesConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub web_search: Option<ProviderNativeToolRoute>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_search: Option<ProviderNativeToolRoute>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code_execution: Option<ProviderNativeToolRoute>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub image_generation: Option<ProviderNativeToolRoute>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub computer: Option<ProviderNativeToolRoute>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bash: Option<ProviderNativeToolRoute>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_editor: Option<ProviderNativeToolRoute>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url_context: Option<ProviderNativeToolRoute>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remote_mcp: Option<ProviderNativeToolRoute>,
}

impl ProviderNativeToolRoutesConfig {
    /// Returns `true` when no native tool routes are configured.
    pub const fn is_empty(&self) -> bool {
        self.web_search.is_none()
            && self.file_search.is_none()
            && self.code_execution.is_none()
            && self.image_generation.is_none()
            && self.computer.is_none()
            && self.bash.is_none()
            && self.text_editor.is_none()
            && self.url_context.is_none()
            && self.remote_mcp.is_none()
    }

    /// Returns the configured route for `tool`, if any.
    pub const fn route_for(&self, tool: ProviderNativeToolKind) -> Option<ProviderNativeToolRoute> {
        match tool {
            ProviderNativeToolKind::WebSearch => self.web_search,
            ProviderNativeToolKind::FileSearch => self.file_search,
            ProviderNativeToolKind::CodeExecution => self.code_execution,
            ProviderNativeToolKind::ImageGeneration => self.image_generation,
            ProviderNativeToolKind::Computer => self.computer,
            ProviderNativeToolKind::Bash => self.bash,
            ProviderNativeToolKind::TextEditor => self.text_editor,
            ProviderNativeToolKind::UrlContext => self.url_context,
            ProviderNativeToolKind::RemoteMcp => self.remote_mcp,
        }
    }
}

/// Optional geographical context passed to a provider-hosted tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderNativeToolUserLocationConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub region: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub city: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
}

impl ProviderNativeToolUserLocationConfig {
    /// Returns `true` when no geographic location fields are populated.
    pub const fn is_empty(&self) -> bool {
        self.country.is_none()
            && self.region.is_none()
            && self.city.is_none()
            && self.timezone.is_none()
    }
}

/// A named remote connector available to a provider-native tool.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderNativeToolConnectorConfig {
    pub server: String,
    pub require_approval: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_filter: Vec<String>,
}

impl Default for ProviderNativeToolConnectorConfig {
    fn default() -> Self {
        Self {
            server: String::new(),
            require_approval: true,
            tool_filter: Vec::new(),
        }
    }
}

/// Provider-hosted tool settings for one configured model route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderHostedToolConfigs {
    #[serde(
        default,
        skip_serializing_if = "ProviderHostedWebSearchConfig::is_empty"
    )]
    pub web_search: ProviderHostedWebSearchConfig,
    #[serde(
        default,
        skip_serializing_if = "ProviderHostedFileSearchConfig::is_empty"
    )]
    pub file_search: ProviderHostedFileSearchConfig,
    #[serde(
        default,
        skip_serializing_if = "ProviderHostedCodeExecutionConfig::is_empty"
    )]
    pub code_execution: ProviderHostedCodeExecutionConfig,
    #[serde(
        default,
        skip_serializing_if = "ProviderHostedImageGenerationConfig::is_empty"
    )]
    pub image_generation: ProviderHostedImageGenerationConfig,
    #[serde(
        default,
        skip_serializing_if = "ProviderHostedUrlContextConfig::is_empty"
    )]
    pub url_context: ProviderHostedUrlContextConfig,
}

impl ProviderHostedToolConfigs {
    /// Returns `true` when no hosted native tool configurations are populated.
    pub fn is_empty(&self) -> bool {
        self.web_search.is_empty()
            && self.file_search.is_empty()
            && self.code_execution.is_empty()
            && self.image_generation.is_empty()
            && self.url_context.is_empty()
    }
}

/// Complete provider-native tool configuration for one model route.
/// Concrete harness settings remain runtime configuration; this value carries
/// only provider-facing routes, hosted options, stable harness references, and
/// connector declarations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderNativeToolsConfig {
    #[serde(
        default,
        skip_serializing_if = "ProviderNativeToolRoutesConfig::is_empty"
    )]
    pub routes: ProviderNativeToolRoutesConfig,
    #[serde(default, skip_serializing_if = "ProviderHostedToolConfigs::is_empty")]
    pub hosted: ProviderHostedToolConfigs,
    #[serde(
        default,
        skip_serializing_if = "ProviderNativeToolHarnessBindings::is_empty"
    )]
    pub harness: ProviderNativeToolHarnessBindings,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub connectors: BTreeMap<String, ProviderNativeToolConnectorConfig>,
}

impl ProviderNativeToolsConfig {
    /// Returns `true` when routes, hosted settings, and harness settings are all empty.
    pub fn is_empty(&self) -> bool {
        self.routes.is_empty()
            && self.hosted.is_empty()
            && self.harness.is_empty()
            && self.connectors.is_empty()
    }

    /// Returns the active native tool bindings derived from this configuration.
    pub fn bindings(&self) -> Vec<ProviderNativeToolBinding> {
        ProviderNativeToolKind::ALL
            .into_iter()
            .filter_map(|tool| {
                let route = self.routes.route_for(tool)?;
                if route == ProviderNativeToolRoute::Disabled {
                    return None;
                }
                if tool == ProviderNativeToolKind::FileSearch
                    && route == ProviderNativeToolRoute::ProviderHosted
                    && self.hosted.file_search.vector_store_ids.is_empty()
                {
                    return None;
                }
                Some(ProviderNativeToolBinding {
                    tool,
                    route,
                    harness: self.harness.binding_for(tool).cloned(),
                    connector_names: if tool == ProviderNativeToolKind::RemoteMcp {
                        self.connectors.keys().cloned().collect()
                    } else {
                        Vec::new()
                    },
                })
            })
            .collect()
    }
}

/// A resolved provider-native tool route with its stable binding references.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ProviderNativeToolBinding {
    pub tool: ProviderNativeToolKind,
    pub route: ProviderNativeToolRoute,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub harness: Option<ProviderNativeToolHarnessRef>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub connector_names: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Summary of a configured provider adapter.
pub struct ProviderAdapterSummary {
    pub adapter_id: String,
    pub enabled: bool,
    pub configured_model_count: usize,
}

/// Complete configured adapter/model routing summary needed by presentation
/// editors. This intentionally exposes only stable route values, not Core's
/// resolved provider schema or authentication implementation details.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProviderConfiguredAdapterModels {
    pub adapter_id: String,
    pub enabled: bool,
    pub model_ids: Vec<String>,
    /// The saved definition of each route, keyed by model id. An editor that
    /// only received bare ids had to rebuild every row from the catalog, which
    /// discarded the user's own values on the next read.
    pub models: std::collections::BTreeMap<String, ConfiguredModelDefinition>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Routing of a provider across its adapters.
pub struct ProviderConfiguredRouting {
    pub provider_id: ProviderId,
    pub adapters: Vec<ProviderConfiguredAdapterModels>,
}

/// Editable endpoint, auth selection, and network settings for a saved provider.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfiguredEditor {
    pub provider_id: String,
    pub enabled: bool,
    pub endpoint: ProviderEndpointConfig,
    pub auth: ProviderConfiguredAuth,
    pub dialect: Option<AdapterDialectPatch>,
    pub request_timeout_secs: u64,
    pub connect_timeout_secs: u64,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub adapter_user_agents: BTreeMap<String, ProviderConfiguredAdapterUserAgent>,
}

/// An editor's saved authentication method and vault reference.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfiguredAuth {
    pub method: AuthMethodId,
    pub credential_id: Option<CredentialId>,
    pub credential_summary: Option<CredentialSummary>,
    #[serde(default, with = "crate::auth_abi::public_auth_config")]
    pub config: BTreeMap<String, Value>,
}

impl fmt::Debug for ProviderConfiguredAuth {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProviderConfiguredAuth")
            .field("method", &self.method)
            .field("credential_id", &self.credential_id)
            .field("credential_summary", &self.credential_summary)
            .field("config", &redact_auth_config_map(&self.config))
            .finish()
    }
}

/// Saved User-Agent settings for one HTTP route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderConfiguredAdapterUserAgent {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_agent: Option<String>,
    #[serde(default)]
    pub has_extra_user_agent_header: bool,
}

/// A fully projected provider entry for catalog/listing presentation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderCatalogEntry {
    pub provider_id: ProviderId,
    pub adapters: Vec<ProviderAdapterSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Adapter entry with resolved models and an optional failure.
pub struct ProviderAdapterModelsEntry {
    pub adapter_id: String,
    pub enabled: bool,
    pub resolved_base_url: Option<String>,
    pub models: Vec<Model>,
    pub failure: Option<agena_failure::Failure>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Listing of adapter model entries for a provider.
pub struct ProviderAdapterModelsListing {
    pub provider_id: String,
    pub adapters: Vec<ProviderAdapterModelsEntry>,
}

/// Provider-derived values required to validate and materialize run options.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProviderModelExecutionOptions {
    pub capabilities: ModelCapabilities,
    pub thinking_modes: Vec<ModelThinkingMode>,
    pub speed_modes: BTreeMap<String, ModelSpeedMode>,
    pub metadata: ModelMetadata,
}

/// Read-only provider catalog required by application-facing provider queries.
///
/// Implementations must resolve the catalog against their current runtime
/// snapshot, so reloads are observed without rebuilding application services.
#[async_trait]
pub trait ProviderCatalog: Send + Sync {
    /// Lists all configured providers and their adapter summaries.
    fn list_providers(&self) -> Vec<ProviderCatalogEntry>;

    /// Returns `true` if `provider_id` is present in the current catalog snapshot.
    fn contains_provider(&self, provider_id: &ProviderId) -> bool;

    /// Returns the configured adapter/model routing for `provider_id`, if present.
    fn configured_routing(&self, provider_id: &ProviderId) -> Option<ProviderConfiguredRouting>;

    /// Returns the editable provider settings for `provider_id`, if present.
    fn configured_editor(&self, provider_id: &ProviderId) -> Option<ProviderConfiguredEditor>;

    /// Synchronous model choices implied by the saved configuration only.
    /// This must not perform remote provider discovery.
    fn configured_local_models(
        &self,
        provider_id: &ProviderId,
    ) -> Result<Vec<Model>, ProviderCatalogError>;

    /// Resolve the one runtime-wide default model selection, if configured.
    /// This is intentionally separate from provider entries: providers do not
    /// carry their own default adapter or model anymore.
    fn default_model(&self) -> Result<Option<ModelRef>, ProviderCatalogError>;

    /// Return the runtime-wide default selection, including optional mode
    /// overrides used when no session/request selection supersedes it.
    fn default_selection(&self) -> agena_domain::ExecutionSelection;

    /// Resolve a CLI/application model target against the current configured
    /// provider catalog. `target` may be a provider or a fully qualified
    /// model target; implementations observe runtime reloads.
    fn resolve_model_target(
        &self,
        target: &str,
        model: Option<&str>,
    ) -> Result<ModelRef, ProviderCatalogError>;

    /// Resolves capabilities, thinking/speed modes, and metadata for `model`.
    fn model_execution_options(
        &self,
        model: &ModelRef,
    ) -> Result<ProviderModelExecutionOptions, ProviderCatalogError>;

    /// Lists all available models for `provider_id`, combining remote discovery
    /// and configured/catalog definitions.
    async fn list_models(
        &self,
        provider_id: &ProviderId,
    ) -> Result<Vec<Model>, ProviderCatalogError>;

    /// Discover provider routes without treating catalog-only additions as
    /// remotely listed models. Implementations may retain partial results.
    async fn discover_models(
        &self,
        provider_id: &ProviderId,
    ) -> Result<crate::ProviderModelDiscovery, ProviderCatalogError> {
        self.list_models(provider_id)
            .await
            .map(crate::ProviderModelDiscovery::from_models)
    }

    /// Lists models for an unsaved provider draft configuration.
    async fn list_provider_draft_models(
        &self,
        request: DraftProviderModelListingRequest,
    ) -> Result<ProviderAdapterModelsListing, ProviderCatalogError>;

    /// Lists models for specific saved adapters of `provider_id`.
    async fn list_saved_adapter_models(
        &self,
        provider_id: &ProviderId,
        adapter_ids: Vec<String>,
    ) -> Result<ProviderAdapterModelsListing, ProviderCatalogError>;
}

/// Narrow provider-model source used while composing a model catalog.
///
/// This excludes persistence, source ranking, refresh policy, and execution
/// configuration so catalog composition can consume an adapter without
/// depending on a concrete provider registry.
#[async_trait]
pub trait ProviderModelSource: Send + Sync {
    /// Returns the IDs of all providers exposed by this source.
    fn provider_ids(&self) -> Vec<ProviderId>;

    /// Lists live models for `provider_id`.
    async fn list_models(
        &self,
        provider_id: &ProviderId,
    ) -> Result<Vec<Model>, ProviderCatalogError>;
}
