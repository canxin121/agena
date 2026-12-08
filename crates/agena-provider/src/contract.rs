use super::*;

/// Selects how Agena tools are exposed to a provider model.
///
/// This is a provider-facing request policy. Core configuration owns the
/// surrounding provider settings, but the runtime adapters consume this value
/// directly from the provider contract.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum AgenaToolMode {
    /// Normal agent routes expose the Tool API unless explicitly disabled.
    #[default]
    ProviderProtocol,
    /// Disables tool declarations and rejects tool calls on this route.
    Disabled,
}

impl AgenaToolMode {
    /// Returns the stable `snake_case` string identifier for this mode.
    pub const fn as_str(&self) -> &'static str {
        match self {
            Self::ProviderProtocol => "provider_protocol",
            Self::Disabled => "disabled",
        }
    }

    /// Returns `true` when the provider Tool API is enabled.
    pub const fn is_provider_protocol(&self) -> bool {
        matches!(self, Self::ProviderProtocol)
    }

    /// Returns `true` when tool exposure is disabled.
    pub const fn is_disabled(&self) -> bool {
        matches!(self, Self::Disabled)
    }

    /// Missing or unknown metadata assumes Tool API support. Only a declared
    /// unsupported capability disables tools.
    pub const fn from_tool_calling_support(support: Option<CapabilitySupport>) -> Self {
        match support {
            Some(CapabilitySupport::Unsupported) => Self::Disabled,
            _ => Self::ProviderProtocol,
        }
    }
}

/// Provider-facing tool exposure configuration for one model route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct AgenaToolsConfig {
    /// Effective tool exposure mode for the route.
    pub mode: AgenaToolMode,
    #[serde(skip)]
    explicitly_configured: bool,
}

impl<'de> Deserialize<'de> for AgenaToolsConfig {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: serde::Deserializer<'de>,
    {
        fn explicit_mode<'de, D>(deserializer: D) -> Result<Option<AgenaToolMode>, D::Error>
        where
            D: serde::Deserializer<'de>,
        {
            AgenaToolMode::deserialize(deserializer).map(Some)
        }

        #[derive(Default, Deserialize)]
        #[serde(default, deny_unknown_fields)]
        struct Wire {
            #[serde(deserialize_with = "explicit_mode")]
            mode: Option<AgenaToolMode>,
        }

        let wire = Wire::deserialize(deserializer)?;
        Ok(wire.mode.map(Self::from_mode).unwrap_or_default())
    }
}

impl AgenaToolsConfig {
    /// A user-selected mode overrides capability metadata, including catalog
    /// declarations. Inherited values must not become overrides on save.
    pub const fn from_mode(mode: AgenaToolMode) -> Self {
        Self {
            mode,
            explicitly_configured: true,
        }
    }

    /// Derives an inherited tool config from model capability metadata.
    pub const fn from_tool_calling_support(support: Option<CapabilitySupport>) -> Self {
        Self {
            mode: AgenaToolMode::from_tool_calling_support(support),
            explicitly_configured: false,
        }
    }

    /// Returns the mode only when it was explicitly configured rather than inherited.
    pub const fn configured_mode(&self) -> Option<AgenaToolMode> {
        if self.explicitly_configured {
            Some(self.mode)
        } else {
            None
        }
    }

    /// Returns `true` if this mode was inherited from capability metadata.
    pub const fn is_inherited(&self) -> bool {
        !self.explicitly_configured
    }

    /// Returns `true` if the effective mode equals `AgenaToolMode::default()`.
    pub fn is_default(&self) -> bool {
        self.mode == AgenaToolMode::default()
    }
}

#[derive(Debug, thiserror::Error)]
/// Error from the provider catalog.
pub enum ProviderCatalogError {
    #[error("provider catalog request is invalid: {0}")]
    InvalidRequest(String),
    #[error("provider catalog entry was not found: {0}")]
    NotFound(String),
    #[error("provider catalog operation failed: {0}")]
    Operation(String),
}

impl ProviderCatalogError {
    /// Preserve a typed invalid-request failure's complete source chain at the
    /// provider catalog boundary.
    pub fn invalid_request_error(error: &(dyn std::error::Error + 'static)) -> Self {
        Self::InvalidRequest(agena_failure::diagnostic::format_error_chain(error))
    }

    /// Preserve a typed catalog operation failure's complete source chain.
    pub fn operation_error(error: &(dyn std::error::Error + 'static)) -> Self {
        Self::Operation(agena_failure::diagnostic::format_error_chain(error))
    }
}

/// Classifies provider failures that affect retry and recovery policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProviderErrorKind {
    /// Credentials are missing, expired, or rejected by the provider.
    Authentication,
    /// Upstream rate limit was exceeded; callers may retry after backoff.
    RateLimited,
    /// Account or billing quota has been exhausted.
    QuotaExceeded,
    /// Input exceeded the model's context window.
    ContextOverflow,
    /// Request payload or parameters were rejected as invalid.
    InvalidRequest,
    /// Provider service is temporarily unavailable or overloaded.
    Unavailable,
    /// Request timed out waiting for a connection or response.
    Timeout,
    /// Network transport or TLS connection failure.
    Connection,
    /// Upstream returned an unparseable or structurally invalid response.
    MalformedResponse,
    /// Upstream violated the expected tool-calling wire protocol.
    ToolProtocolViolation,
    /// Local provider, endpoint, or model configuration is invalid.
    Misconfiguration,
    /// Unexpected internal provider or adapter error.
    Internal,
}

/// Persistence provenance for a provider model-catalog snapshot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelCatalogSnapshotSourceKind {
    Generated,
    Cache,
}

impl ModelCatalogSnapshotSourceKind {
    /// Stable persistence tag used by storage adapters.
    pub const fn as_persisted(self) -> &'static str {
        match self {
            Self::Generated => "generated",
            Self::Cache => "cache",
        }
    }

    /// Parses the stable persistence tag without depending on a concrete
    /// database or application error type.
    pub fn from_persisted(value: &str) -> Result<Self, String> {
        match value {
            "generated" => Ok(Self::Generated),
            "cache" => Ok(Self::Cache),
            other => Err(format!("invalid model catalog cache source `{other}`")),
        }
    }
}

/// Stable key identifying one configured provider adapter/model route.
pub type ProviderModelRouteKey = (String, String);

/// Runtime model-catalog data supplied to provider adapters.
///
/// Persistence formats, source-ranking metadata, and refresh timing policy
/// remain outside this crate; those are concrete catalog/runtime concerns.
/// This value contains only the resolved provider-facing model definitions
/// needed while listing and enriching models at runtime.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProviderModelCatalog {
    pub models: BTreeMap<String, ConfiguredModelDefinition>,
    pub appendable_model_ids: std::collections::BTreeSet<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
/// Answer verbosity support documented for one upstream provider API.
pub struct CatalogProviderVerbosityProfile {
    pub supported: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub levels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_default: Option<String>,
}

/// API-facing model catalog record independent of core persistence and ranking.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
pub struct CatalogModelRecord {
    pub model_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub provider_sources: Vec<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub verbosity_by_provider: BTreeMap<String, CatalogProviderVerbosityProfile>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<ModelLifecycle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge_cutoff: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_updated: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_weights: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_parallel_tool_calls: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_verbosity: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_verbosity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_temperature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_top_p: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_top_k: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_reasoning_interleaved: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_reasoning_field: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_modalities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<ModelPricing>,
    #[serde(default, skip_serializing_if = "ConfiguredModelModeMap::is_empty")]
    pub thinking_modes: ConfiguredModelModeMap<ConfiguredModelThinkingMode>,
    #[serde(default, skip_serializing_if = "ConfiguredModelModeMap::is_empty")]
    pub speed_modes: ConfiguredModelModeMap<ConfiguredModelSpeedMode>,
    #[serde(flatten)]
    pub capabilities: ModelCapabilityPatch,
}

/// Provider-specific ordering hints used when composing live model catalogs.
/// The ranking policy is concrete-layer-owned; this value keeps the catalog
/// service independent of provider configuration structs.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ProviderModelPriorities {
    values: BTreeMap<String, i32>,
}

impl ProviderModelPriorities {
    /// Creates a provider priority map from explicit per-provider priority values.
    pub fn new(values: BTreeMap<String, i32>) -> Self {
        Self { values }
    }

    /// Returns the configured priority for `provider_id`, or `0` if unset.
    pub fn get(&self, provider_id: &str) -> i32 {
        self.values.get(provider_id).copied().unwrap_or_default()
    }

    /// Returns `true` if no explicit provider priorities are configured.
    pub fn is_empty(&self) -> bool {
        self.values.is_empty()
    }
}

/// Transport-neutral provider HTTP timeout settings.
/// Concrete client construction remains in the runtime/infrastructure layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderHttpClientConfig {
    pub timeout: Duration,
    pub connect_timeout: Duration,
}

/// Transport selected for Gemini streaming requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GeminiStreamMode {
    Sse,
    RealtimeWebSocket,
}

/// Backend protocol selected for OpenAI Responses adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenAiResponsesBackend {
    Api,
    ChatgptCodex,
}

/// Provider identity profile used by OpenAI-compatible adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OpenAiProfile {
    Standard,
    GithubCopilot,
}

/// Provider identity profile used by Anthropic-compatible adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnthropicProfile {
    Standard,
    GithubCopilot,
}

/// SAP AI Core service-key payload supplied to provider authentication.
#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
pub struct SapAiCoreServiceKey {
    pub clientid: String,
    pub clientsecret: String,
    pub url: String,
    pub serviceurls: SapAiCoreServiceUrls,
}

#[derive(Debug, Clone, Deserialize, PartialEq, Eq)]
/// Service URLs of the SAP AI Core gateway.
pub struct SapAiCoreServiceUrls {
    #[serde(rename = "AI_API_URL")]
    pub ai_api_url: String,
}

/// Parsed OAuth redirect result returned by provider authorization flows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthCallback {
    pub code: String,
    pub state: String,
    /// RFC 9207 authorization-response issuer, when returned by the server.
    pub issuer: Option<String>,
}

/// Provider-facing GitLab routing and feature configuration.
#[derive(Debug, Clone)]
pub struct GitlabProviderConfig {
    pub instance_url: String,
    pub ai_gateway_url: String,
    pub default_model: String,
    pub ai_gateway_headers: HashMap<String, String>,
    pub feature_flags: HashMap<String, bool>,
}

impl Default for ProviderHttpClientConfig {
    fn default() -> Self {
        Self {
            timeout: Duration::from_secs(120),
            connect_timeout: Duration::from_secs(15),
        }
    }
}

/// Browser OAuth authorization data returned by a concrete provider adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OAuthAuthorizeStart {
    pub authorize_url: String,
    pub state: String,
    pub pkce_verifier: String,
}

/// Device-code authorization data returned by a concrete provider adapter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeviceCodeStart {
    pub verification_url: String,
    pub user_code: String,
    pub device_code: String,
    pub interval_seconds: u64,
}

/// Provider-normalized reason for a completed generation.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", content = "raw", rename_all = "snake_case")]
pub enum CompletionFinishReason {
    /// Model completed its turn normally.
    Stop,
    /// Generation stopped because the output token limit was reached.
    Length,
    /// Model stopped to invoke one or more tool calls.
    ToolCalls,
    /// Output was blocked by a provider safety or content filter.
    ContentFilter,
    /// Model explicitly refused to fulfill the request.
    Refusal,
    /// Provider paused a long-running turn and expects continuation.
    PauseTurn,
    /// Generation stopped because the model context window was exceeded.
    ContextWindowExceeded,
    /// Unrecognized provider-specific finish reason string.
    Other(String),
}

/// The provider protocol family used for capability and model-mode resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CapabilityFamily {
    OpenAi,
    OpenAiCompatible,
    Anthropic,
    Gemini,
    Bedrock,
    Gitlab,
}

/// Provider-facing capability lookup contract. Concrete rule tables and
/// runtime/configuration composition remain outside this contract crate.
pub trait CapabilityResolver: Send + Sync {
    /// Returns the default `ModelCapabilities` for `model` within the given `family`.
    fn capabilities_for_family(
        &self,
        family: CapabilityFamily,
        model: &str,
    ) -> agena_domain::ModelCapabilities;
}

/// Provider-facing capability dimensions used by model catalog/configuration values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ModelCapabilityFeature {
    ToolCalling,
    Streaming,
    Reasoning,
    StructuredOutput,
    #[serde(rename = "temperature")]
    Temperature,
}

impl AsRef<str> for ModelCapabilityFeature {
    fn as_ref(&self) -> &str {
        match self {
            Self::ToolCalling => "tool_calling",
            Self::Streaming => "streaming",
            Self::Reasoning => "reasoning",
            Self::StructuredOutput => "structured_output",
            Self::Temperature => "temperature",
        }
    }
}

impl std::fmt::Display for ModelCapabilityFeature {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_ref())
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(bound(serialize = "T: Serialize", deserialize = "T: Deserialize<'de>"))]
/// Body of a capability selection patch.
pub struct CapabilitySelectionPatchBody<T> {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub supported: Vec<T>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unsupported: Vec<T>,
}

impl<T> CapabilitySelectionPatchBody<T> {
    /// Returns `true` when neither `supported` nor `unsupported` contains any entries.
    pub fn is_empty(&self) -> bool {
        self.supported.is_empty() && self.unsupported.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
#[serde(bound(serialize = "T: Serialize", deserialize = "T: Deserialize<'de>"))]
/// Patch selecting supported or unsupported capabilities.
pub enum CapabilitySelectionPatch<T> {
    Supported(Vec<T>),
    Patch(CapabilitySelectionPatchBody<T>),
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
/// Patch of model capabilities (input modalities and features).
pub struct ModelCapabilityPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<CapabilitySelectionPatch<agena_domain::ModelInputModality>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub features: Option<CapabilitySelectionPatch<ModelCapabilityFeature>>,
}

impl ModelCapabilityPatch {
    /// Returns `true` when no input-modality or feature capability overrides are set.
    pub fn is_empty(&self) -> bool {
        self.input
            .as_ref()
            .is_none_or(CapabilitySelectionPatch::is_empty)
            && self
                .features
                .as_ref()
                .is_none_or(CapabilitySelectionPatch::is_empty)
    }

    /// Lay this route's capability selections over the catalog entry's.
    pub fn over(&self, catalog: &Self) -> Self {
        Self {
            input: self.input.clone().or_else(|| catalog.input.clone()),
            features: self.features.clone().or_else(|| catalog.features.clone()),
        }
    }

    /// Returns the overridden `CapabilitySupport` for `modality`, if configured.
    pub fn input_support(&self, modality: ModelInputModality) -> Option<CapabilitySupport> {
        self.input.as_ref().and_then(|selection| {
            if selection.supported().contains(&modality) {
                Some(CapabilitySupport::Supported)
            } else if selection.unsupported().contains(&modality) {
                Some(CapabilitySupport::Unsupported)
            } else {
                None
            }
        })
    }

    /// Returns the overridden `CapabilitySupport` for `feature`, if configured.
    pub fn feature_support(&self, feature: ModelCapabilityFeature) -> Option<CapabilitySupport> {
        self.features.as_ref().and_then(|selection| {
            if selection.supported().contains(&feature) {
                Some(CapabilitySupport::Supported)
            } else if selection.unsupported().contains(&feature) {
                Some(CapabilitySupport::Unsupported)
            } else {
                None
            }
        })
    }

    /// Validates that no input modality or capability feature appears as both supported and unsupported.
    pub fn validate(&self) -> Result<(), String> {
        validate_selection(self.input.as_ref(), |value| match value {
            ModelInputModality::Text => "text",
            ModelInputModality::Image => "image",
            ModelInputModality::Document => "document",
            ModelInputModality::Audio => "audio",
            ModelInputModality::Video => "video",
            ModelInputModality::File => "file",
        })?;
        validate_selection(self.features.as_ref(), |value| match value {
            ModelCapabilityFeature::ToolCalling => "tool_calling",
            ModelCapabilityFeature::Streaming => "streaming",
            ModelCapabilityFeature::Reasoning => "reasoning",
            ModelCapabilityFeature::StructuredOutput => "structured_output",
            ModelCapabilityFeature::Temperature => "temperature",
        })
    }

    /// Replaces `self` in place with its normalized, compact resolved patch representation.
    pub fn normalize_compact_patch(&mut self) {
        *self = self.normalized_resolved_patch();
    }

    /// Returns a normalized copy of this patch with deduplicated, canonically ordered selections.
    pub fn normalized_resolved_patch(&self) -> Self {
        let inputs = [
            ModelInputModality::Text,
            ModelInputModality::Image,
            ModelInputModality::Document,
            ModelInputModality::Audio,
            ModelInputModality::Video,
            ModelInputModality::File,
        ];
        let features = [
            ModelCapabilityFeature::ToolCalling,
            ModelCapabilityFeature::Streaming,
            ModelCapabilityFeature::Reasoning,
            ModelCapabilityFeature::StructuredOutput,
            ModelCapabilityFeature::Temperature,
        ];
        Self {
            input: compact_selection(
                inputs
                    .into_iter()
                    .map(|value| (value, self.input_support(value))),
            ),
            features: compact_selection(
                features
                    .into_iter()
                    .map(|value| (value, self.feature_support(value))),
            ),
        }
    }

    /// Applies this capability patch onto `capabilities` and returns the updated value.
    pub fn apply_to(&self, mut capabilities: ModelCapabilities) -> ModelCapabilities {
        if let Some(selection) = &self.input {
            for value in selection.supported() {
                set_input(&mut capabilities, *value, CapabilitySupport::Supported);
            }
            for value in selection.unsupported() {
                set_input(&mut capabilities, *value, CapabilitySupport::Unsupported);
            }
        }
        if let Some(selection) = &self.features {
            for value in selection.supported() {
                set_feature(&mut capabilities, *value, CapabilitySupport::Supported);
            }
            for value in selection.unsupported() {
                set_feature(&mut capabilities, *value, CapabilitySupport::Unsupported);
            }
        }
        capabilities
    }
}

fn validate_selection<T>(
    selection: Option<&CapabilitySelectionPatch<T>>,
    name: impl Fn(&T) -> &'static str,
) -> Result<(), String> {
    let Some(selection) = selection else {
        return Ok(());
    };
    let supported = selection
        .supported()
        .iter()
        .map(&name)
        .collect::<std::collections::BTreeSet<_>>();
    if supported.len() != selection.supported().len() {
        return Err("capability listed more than once".to_owned());
    }
    let unsupported = selection
        .unsupported()
        .iter()
        .map(name)
        .collect::<std::collections::BTreeSet<_>>();
    if unsupported.len() != selection.unsupported().len() {
        return Err("capability listed more than once".to_owned());
    }
    if supported.intersection(&unsupported).next().is_some() {
        return Err("capability cannot be both supported and unsupported".to_owned());
    }
    Ok(())
}

fn compact_selection<T>(
    values: impl Iterator<Item = (T, Option<CapabilitySupport>)>,
) -> Option<CapabilitySelectionPatch<T>> {
    let mut supported = Vec::new();
    let mut unsupported = Vec::new();
    for (value, support) in values {
        match support {
            Some(CapabilitySupport::Supported) => supported.push(value),
            Some(CapabilitySupport::Unsupported) => unsupported.push(value),
            _ => {}
        }
    }
    CapabilitySelectionPatch::optional_from_supported_unsupported(supported, unsupported)
}

fn set_input(
    capabilities: &mut ModelCapabilities,
    modality: ModelInputModality,
    support: CapabilitySupport,
) {
    match modality {
        ModelInputModality::Text => capabilities.text_input = support,
        ModelInputModality::Image => capabilities.image_input = support,
        ModelInputModality::Document => capabilities.document_input = support,
        ModelInputModality::Audio => capabilities.audio_input = support,
        ModelInputModality::Video => capabilities.video_input = support,
        ModelInputModality::File => capabilities.file_input = support,
    }
}

fn set_feature(
    capabilities: &mut ModelCapabilities,
    feature: ModelCapabilityFeature,
    support: CapabilitySupport,
) {
    match feature {
        ModelCapabilityFeature::ToolCalling => capabilities.tool_calling = support,
        ModelCapabilityFeature::Streaming => capabilities.streaming = support,
        ModelCapabilityFeature::Reasoning => capabilities.reasoning = support,
        ModelCapabilityFeature::StructuredOutput => capabilities.structured_output = support,
        ModelCapabilityFeature::Temperature => capabilities.temperature_supported = support,
    }
}

impl<T> CapabilitySelectionPatch<T> {
    /// Returns `true` when this selection patch specifies no supported or unsupported entries.
    pub fn is_empty(&self) -> bool {
        match self {
            Self::Supported(values) => values.is_empty(),
            Self::Patch(values) => values.is_empty(),
        }
    }

    /// Returns the slice of explicitly supported items in this selection patch.
    pub fn supported(&self) -> &[T] {
        match self {
            Self::Supported(values) => values,
            Self::Patch(values) => &values.supported,
        }
    }

    /// Returns the slice of explicitly unsupported items in this selection patch.
    pub fn unsupported(&self) -> &[T] {
        match self {
            Self::Supported(_) => &[],
            Self::Patch(values) => &values.unsupported,
        }
    }

    /// Constructs a compact selection patch from `supported` and `unsupported` item lists.
    pub fn from_supported_unsupported(supported: Vec<T>, unsupported: Vec<T>) -> Self {
        if unsupported.is_empty() {
            Self::Supported(supported)
        } else {
            Self::Patch(CapabilitySelectionPatchBody {
                supported,
                unsupported,
            })
        }
    }

    /// Constructs a selection patch when at least one of `supported` or `unsupported` is non-empty.
    pub fn optional_from_supported_unsupported(
        supported: Vec<T>,
        unsupported: Vec<T>,
    ) -> Option<Self> {
        (!supported.is_empty() || !unsupported.is_empty())
            .then(|| Self::from_supported_unsupported(supported, unsupported))
    }
}

pub use agena_domain::{ConfiguredModeDefault, ConfiguredThinkingStrategy};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(bound(serialize = "T: Serialize", deserialize = "T: Deserialize<'de>"))]
/// Map of per-mode configuration values.
pub struct ConfiguredModelModeMap<T> {
    #[serde(default, skip_serializing_if = "ConfiguredModeDefault::is_inherit")]
    pub default: ConfiguredModeDefault,
    #[serde(flatten)]
    pub modes: BTreeMap<String, T>,
}

impl<T> ConfiguredModelModeMap<T> {
    /// Returns `true` when the default mode is inherited and no mode overrides are configured.
    pub fn is_empty(&self) -> bool {
        self.default.is_inherit() && self.modes.is_empty()
    }

    /// Lay this route's mode map over the catalog entry's map, per selector.
    /// A selector the route lists replaces the entry's; the rest come from it.
    pub fn over(&self, catalog: &Self) -> Self
    where
        T: Clone,
    {
        let mut modes = catalog.modes.clone();
        for (selector, mode) in &self.modes {
            modes.insert(selector.clone(), mode.clone());
        }
        Self {
            default: if self.default.is_inherit() {
                catalog.default.clone()
            } else {
                self.default.clone()
            },
            modes,
        }
    }
}

impl<T> std::ops::Deref for ConfiguredModelModeMap<T> {
    type Target = BTreeMap<String, T>;
    fn deref(&self) -> &Self::Target {
        &self.modes
    }
}

impl<T> std::ops::DerefMut for ConfiguredModelModeMap<T> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.modes
    }
}

impl<T> From<BTreeMap<String, T>> for ConfiguredModelModeMap<T> {
    fn from(modes: BTreeMap<String, T>) -> Self {
        Self {
            default: ConfiguredModeDefault::Inherit,
            modes,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
/// Configured speed mode of a model.
pub struct ConfiguredModelSpeedMode {
    #[serde(skip)]
    pub is_default: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "ModelSpeedModeRequestOverride::is_empty"
    )]
    pub request_override: ModelSpeedModeRequestOverride,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub adapter_overrides: BTreeMap<String, ModelSpeedModeRequestOverride>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(deny_unknown_fields)]
/// Configured thinking mode of a model.
pub struct ConfiguredModelThinkingMode {
    #[serde(skip)]
    pub is_default: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip)]
    pub preset: Option<String>,
    #[serde(skip)]
    pub thinking: Option<ThinkingRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub strategy: Option<ConfiguredThinkingStrategy>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<ReasoningEffort>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub budget_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<ThinkingDisplay>,
    #[serde(
        default,
        skip_serializing_if = "ModelSpeedModeRequestOverride::is_empty"
    )]
    pub request_override: ModelSpeedModeRequestOverride,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub adapter_overrides: BTreeMap<String, ModelSpeedModeRequestOverride>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
/// Full configured definition of a provider model.
pub struct ConfiguredModelDefinition {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<agena_domain::ModelLifecycle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge_cutoff: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_updated: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_weights: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_parallel_tool_calls: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_verbosity: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_verbosity: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verbosity_levels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_default_verbosity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_temperature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_top_p: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_top_k: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_reasoning_interleaved: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_reasoning_field: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_modalities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<agena_domain::ModelPricing>,
    #[serde(default, skip_serializing_if = "ConfiguredModelModeMap::is_empty")]
    pub thinking_modes: ConfiguredModelModeMap<ConfiguredModelThinkingMode>,
    #[serde(default, skip_serializing_if = "ConfiguredModelModeMap::is_empty")]
    pub speed_modes: ConfiguredModelModeMap<ConfiguredModelSpeedMode>,
    #[serde(flatten)]
    pub capabilities: ModelCapabilityPatch,
    /// Catalog entry that supplies this route's definition.
    ///
    /// It is the base of the merge: the entry's metadata, limits, capabilities
    /// and modes apply first, then every other field set on this route overrides
    /// it. Written on its own, the route simply mirrors the entry and keeps
    /// following catalog refreshes; add fields next to it to override just those.
    /// Unset, the route resolves the catalog entry automatically from its model
    /// id, which is what a route with no configuration does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_model_id: Option<String>,
}

impl ConfiguredModelDefinition {
    /// Lay this route's saved fields over a catalog entry's definition.
    ///
    /// The entry is the base and every field this route sets overrides it, so
    /// writing only `catalog_model_id` mirrors the entry exactly while adding a
    /// field next to it overrides just that field. Mode maps are merged per
    /// selector; `manual_overrides` no longer exists because the precedence is
    /// expressed by what the route writes, not by a switch.
    pub fn over(self, catalog: &Self) -> Self {
        Self {
            lifecycle: self.lifecycle.or(catalog.lifecycle),
            context_window_tokens: self.context_window_tokens.or(catalog.context_window_tokens),
            max_input_tokens: self.max_input_tokens.or(catalog.max_input_tokens),
            max_output_tokens: self.max_output_tokens.or(catalog.max_output_tokens),
            display_name: self.display_name.or_else(|| catalog.display_name.clone()),
            description: self.description.or_else(|| catalog.description.clone()),
            knowledge_cutoff: self
                .knowledge_cutoff
                .or_else(|| catalog.knowledge_cutoff.clone()),
            release_date: self.release_date.or_else(|| catalog.release_date.clone()),
            last_updated: self.last_updated.or_else(|| catalog.last_updated.clone()),
            open_weights: self.open_weights.or(catalog.open_weights),
            supports_parallel_tool_calls: self
                .supports_parallel_tool_calls
                .or(catalog.supports_parallel_tool_calls),
            supports_verbosity: self.supports_verbosity.or(catalog.supports_verbosity),
            default_verbosity: self
                .default_verbosity
                .or_else(|| catalog.default_verbosity.clone()),
            verbosity_levels: if self.verbosity_levels.is_empty() {
                catalog.verbosity_levels.clone()
            } else {
                self.verbosity_levels
            },
            provider_default_verbosity: self
                .provider_default_verbosity
                .or_else(|| catalog.provider_default_verbosity.clone()),
            default_temperature: self
                .default_temperature
                .or_else(|| catalog.default_temperature.clone()),
            default_top_p: self.default_top_p.or_else(|| catalog.default_top_p.clone()),
            default_top_k: self.default_top_k.or(catalog.default_top_k),
            assistant_reasoning_interleaved: self
                .assistant_reasoning_interleaved
                .or(catalog.assistant_reasoning_interleaved),
            assistant_reasoning_field: self
                .assistant_reasoning_field
                .or_else(|| catalog.assistant_reasoning_field.clone()),
            output_modalities: if self.output_modalities.is_empty() {
                catalog.output_modalities.clone()
            } else {
                self.output_modalities
            },
            pricing: self.pricing.or_else(|| catalog.pricing.clone()),
            thinking_modes: self.thinking_modes.over(&catalog.thinking_modes),
            speed_modes: self.speed_modes.over(&catalog.speed_modes),
            capabilities: self.capabilities.over(&catalog.capabilities),
            // The entry keeps its own key; the route keeps the id it matched.
            catalog_model_id: self
                .catalog_model_id
                .or_else(|| catalog.catalog_model_id.clone()),
        }
    }

    /// Returns `true` when no lifecycle, token limit, or pricing overrides are set.
    pub fn is_empty(&self) -> bool {
        self.lifecycle.is_none()
            && self.context_window_tokens.is_none()
            && self.max_input_tokens.is_none()
            && self.max_output_tokens.is_none()
            && self.display_name.is_none()
            && self.description.is_none()
            && self.knowledge_cutoff.is_none()
            && self.release_date.is_none()
            && self.last_updated.is_none()
            && self.open_weights.is_none()
            && self.supports_parallel_tool_calls.is_none()
            && self.supports_verbosity.is_none()
            && self.default_verbosity.is_none()
            && self.verbosity_levels.is_empty()
            && self.provider_default_verbosity.is_none()
            && self.default_temperature.is_none()
            && self.default_top_p.is_none()
            && self.default_top_k.is_none()
            && self.assistant_reasoning_interleaved.is_none()
            && self.assistant_reasoning_field.is_none()
            && self.output_modalities.is_empty()
            && self.pricing.is_none()
            && self.thinking_modes.is_empty()
            && self.speed_modes.is_empty()
            && self.capabilities.is_empty()
    }

    /// Materializes a `ModelMetadata` value from the configured metadata fields.
    pub fn metadata(&self) -> ModelMetadata {
        ModelMetadata {
            lifecycle: self.lifecycle,
            limits: agena_domain::ModelTokenLimits {
                context_window_tokens: self.context_window_tokens,
                max_input_tokens: self.max_input_tokens,
                max_output_tokens: self.max_output_tokens,
            },
            description: self.description.clone(),
            knowledge_cutoff: self.knowledge_cutoff.clone(),
            release_date: self.release_date.clone(),
            last_updated: self.last_updated.clone(),
            open_weights: self.open_weights,
            supports_parallel_tool_calls: self.supports_parallel_tool_calls,
            supports_verbosity: self.supports_verbosity,
            default_verbosity: self.default_verbosity.clone(),
            verbosity_levels: self.verbosity_levels.clone(),
            provider_default_verbosity: self.provider_default_verbosity.clone(),
            default_temperature: self.default_temperature.clone(),
            default_top_p: self.default_top_p.clone(),
            default_top_k: self.default_top_k,
            assistant_reasoning_interleaved: self.assistant_reasoning_interleaved,
            assistant_reasoning_field: self.assistant_reasoning_field.clone(),
            output_modalities: self.output_modalities.clone(),
            pricing: self.pricing.clone(),
        }
    }

    /// Applies this configured model override onto `model` using the supplied capability and metadata fallbacks.
    pub fn apply_to_model(
        &self,
        mut model: Model,
        capability_fallback: &ModelCapabilities,
        metadata_fallback: &ModelMetadata,
    ) -> Model {
        if let Some(display_name) = &self.display_name {
            model.display_name = Some(display_name.clone());
        }
        model.capabilities = self.capabilities.apply_to(
            model
                .capabilities
                .clone()
                .merged_with_fallbacks_from(capability_fallback),
        );
        model.metadata = self.metadata().merged_with_fallbacks_from(
            &model
                .metadata
                .clone()
                .merged_with_fallbacks_from(metadata_fallback),
        );
        model.thinking_modes = configured_models::apply_configured_thinking_modes(
            model.thinking_modes,
            &self.thinking_modes,
        );
        model.speed_modes = apply_configured_speed_modes(model.speed_modes, &self.speed_modes);
        model
    }
}

/// Merge configured speed modes and their default through the same path as model inventory.
pub fn apply_configured_speed_modes(
    mut modes: BTreeMap<String, ModelSpeedMode>,
    configured: &ConfiguredModelModeMap<ConfiguredModelSpeedMode>,
) -> BTreeMap<String, ModelSpeedMode> {
    for (name, patch) in configured.iter() {
        match patch.apply_to_mode(modes.get(name)) {
            Some(mode) => {
                modes.insert(name.clone(), mode);
            }
            None => {
                modes.remove(name);
            }
        }
    }
    if let Some(default_name) = configured.default.mode() {
        for (name, mode) in &mut modes {
            mode.is_default = name == default_name;
        }
    }
    modes
}

impl ConfiguredModelThinkingMode {
    /// Returns `true` when no thinking-mode display, default, or preset overrides are set.
    pub fn is_empty(&self) -> bool {
        self.is_default.is_none()
            && self.display_name.is_none()
            && self.description.is_none()
            && self.preset.is_none()
            && self.thinking.is_none()
            && self.strategy.is_none()
            && self.effort.is_none()
            && self.budget_tokens.is_none()
            && self.display.is_none()
            && self.request_override.is_empty()
            && self.adapter_overrides.is_empty()
            && !self.disabled
    }

    /// Applies this configured thinking-mode override onto `base`, returning `None` if disabled.
    pub fn apply_to_mode(&self, base: Option<&ModelThinkingMode>) -> Option<ModelThinkingMode> {
        if self.disabled {
            return None;
        }
        let mut mode = base.cloned().unwrap_or_default();
        if let Some(value) = self.is_default {
            mode.is_default = value;
        }
        if let Some(value) = &self.display_name {
            mode.display_name = Some(value.clone());
        }
        if let Some(value) = &self.description {
            mode.description = Some(value.clone());
        }
        if let Some(value) = &self.preset {
            mode.preset = Some(value.clone());
        }
        if let Some(value) = &self.thinking {
            mode.thinking = Some(value.clone());
        }
        mode.request_override = mode.request_override.merged_with(&self.request_override);
        for (adapter, value) in &self.adapter_overrides {
            let merged = mode
                .adapter_overrides
                .get(adapter)
                .cloned()
                .unwrap_or_default()
                .merged_with(value);
            mode.adapter_overrides.insert(adapter.clone(), merged);
        }
        Some(mode)
    }
}

    /// Computes the canonical payload selector string for a `ConfiguredModelThinkingMode`, if any.
pub fn configured_thinking_payload_selector(mode: &ConfiguredModelThinkingMode) -> Option<String> {
    ModelThinkingMode {
        preset: mode.preset.clone(),
        thinking: mode.thinking.clone(),
        ..Default::default()
    }
    .selector()
    .map(|value| value.into_owned())
}

impl From<Vec<ConfiguredModelThinkingMode>>
    for ConfiguredModelModeMap<ConfiguredModelThinkingMode>
{
    fn from(values: Vec<ConfiguredModelThinkingMode>) -> Self {
        let mut result = Self::default();
        for mut mode in values {
            if let Some(name) = configured_thinking_payload_selector(&mode) {
                if mode.is_default == Some(true) {
                    result.default = ConfiguredModeDefault::Mode(name.clone());
                }
                match mode.thinking.take() {
                    Some(ThinkingRequest::Disabled) => {
                        mode.strategy = Some(ConfiguredThinkingStrategy::Disabled);
                    }
                    Some(ThinkingRequest::Effort { effort }) => {
                        mode.strategy = Some(ConfiguredThinkingStrategy::Effort);
                        mode.effort = Some(effort);
                    }
                    Some(ThinkingRequest::Budget { budget_tokens }) => {
                        mode.strategy = Some(ConfiguredThinkingStrategy::Budget);
                        mode.budget_tokens = Some(budget_tokens);
                    }
                    Some(ThinkingRequest::Adaptive { effort, display }) => {
                        mode.strategy = Some(ConfiguredThinkingStrategy::Adaptive);
                        mode.effort = effort;
                        mode.display = display;
                    }
                    None => {
                        mode.strategy
                            .get_or_insert(ConfiguredThinkingStrategy::RequestOnly);
                    }
                }
                mode.preset = None;
                result.modes.insert(name, mode);
            }
        }
        result
    }
}

impl ConfiguredModelSpeedMode {
    /// Returns `true` when no speed-mode display, default, or request overrides are set.
    pub fn is_empty(&self) -> bool {
        self.is_default.is_none()
            && self.display_name.is_none()
            && self.description.is_none()
            && self.request_override.is_empty()
            && self.adapter_overrides.is_empty()
            && !self.disabled
    }
    /// Applies this configured speed-mode override onto `base`, returning `None` if disabled.
    pub fn apply_to_mode(&self, base: Option<&ModelSpeedMode>) -> Option<ModelSpeedMode> {
        if self.disabled {
            return None;
        }
        let mut mode = base.cloned().unwrap_or_default();
        if let Some(value) = self.is_default {
            mode.is_default = value;
        }
        if let Some(value) = &self.display_name {
            mode.display_name = Some(value.clone());
        }
        if let Some(value) = &self.description {
            mode.description = Some(value.clone());
        }
        mode.request_override = mode.request_override.merged_with(&self.request_override);
        for (adapter, value) in &self.adapter_overrides {
            let merged = mode
                .adapter_overrides
                .get(adapter)
                .cloned()
                .unwrap_or_default()
                .merged_with(value);
            mode.adapter_overrides.insert(adapter.clone(), merged);
        }
        Some(mode)
    }
}

impl CompletionFinishReason {
    /// Normalizes a raw provider finish-reason string into a `CompletionFinishReason`.
    pub fn from_provider(value: Option<impl AsRef<str>>) -> Option<Self> {
        let value = value?;
        let raw = value.as_ref().trim();
        if raw.is_empty() {
            return None;
        }

        Some(match raw.to_ascii_lowercase().replace('-', "_").as_str() {
            "stop" | "end_turn" | "message_stop" | "completed" => Self::Stop,
            "length" | "max_tokens" | "max_output_tokens" => Self::Length,
            "tool_calls" | "tool_use" | "function_call" => Self::ToolCalls,
            "content_filter" | "safety" | "blocked" => Self::ContentFilter,
            "refusal" | "refused" => Self::Refusal,
            "pause_turn" => Self::PauseTurn,
            "model_context_window_exceeded"
            | "context_window_exceeded"
            | "context_length_exceeded" => Self::ContextWindowExceeded,
            _ => Self::Other(raw.to_owned()),
        })
    }

    /// Normalize a provider terminal finish reason so downstream code can use
    /// one consistent signal: "did the model request tools this turn?".
    /// Providers commonly report `stop` (or omit the reason entirely) on
    /// tool-calling turns; when at least one tool call is present this is
    /// normalized to `ToolCalls`. Length/content-filter/other abnormal reasons
    /// are preserved verbatim so truncation and refusals are never masked by
    /// the tool-call normalization.
    pub fn normalize_with_tool_calls(
        finish_reason: Option<Self>,
        saw_tool_call: bool,
    ) -> Option<Self> {
        if saw_tool_call && matches!(finish_reason, None | Some(Self::Stop)) {
            return Some(Self::ToolCalls);
        }
        finish_reason
    }
}

/// A provider-returned function call, independent from local execution tools.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CompletionToolCall {
    Function {
        id: String,
        name: String,
        #[serde(default)]
        arguments_json: String,
    },
}

/// Provider-facing declaration of one runtime-owned protocol function.
///
/// This covers the fixed Tool API and runtime control decisions.
///
/// This contains only the provider wire contract. Protocol registration and
/// dispatch are runtime-owned and independent from plugin tool registration.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ToolApiDefinition {
    pub name: String,
    pub description: String,
    pub input_schema: serde_json::Value,
    pub output_schema: serde_json::Value,
}

/// One non-token billing dimension reported or estimated for a provider request.
///
/// Unknown or account-specific prices remain `None` and mark the enclosing
/// estimate incomplete instead of being silently treated as free.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct BillableUsageItem {
    pub kind: String,
    pub quantity: f64,
    pub unit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unit_price_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cost_usd: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing_source: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// Usage generated by an ordinary Agena tool that internally called an AI
/// service. It is stored on the outer assistant message while retaining its
/// actual provider/model identity for reporting and budget enforcement.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AttributedCompletionUsage {
    pub provider_id: String,
    pub model_id: String,
    pub operation: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_id: Option<String>,
    pub usage: Box<CompletionUsage>,
}

/// Private metadata key used by provider-backed ordinary tools to transfer
/// nested usage through the existing plugin ABI. Runtime removes this value
/// before the tool metadata is shown to the model.
pub const PROVIDER_TOOL_USAGE_METADATA_KEY: &str = "agena.provider_tool_usage";

/// Normalized token and cost accounting for one provider request.
///
/// Token categories used by `own_total_tokens` are mutually exclusive:
/// `input_tokens` excludes cache reads/writes and `output_tokens` excludes
/// reasoning. TTL-specific writes and tool-use tokens are informational
/// breakdowns. `other_tokens` reconciles a provider-reported authoritative
/// total when additional internal token categories exist.
#[derive(Debug, Clone, Serialize, Deserialize, Default, PartialEq)]
#[serde(default, deny_unknown_fields)]
pub struct CompletionUsage {
    pub requests: u64,
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub reasoning_tokens: u64,
    pub cache_write_tokens: u64,
    pub cache_write_5m_tokens: u64,
    pub cache_write_1h_tokens: u64,
    pub cache_read_tokens: u64,
    pub tool_use_tokens: u64,
    pub other_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cache_write_30m_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cache_write_12h_tokens: u64,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub server_tool_use_requests: u64,

    /// Tokens from the final physical request, before billing usage from
    /// internal protocol-repair attempts is added. Context occupancy must use
    /// one request even when the logical completion bills several requests.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_usage: Option<agena_domain::PromptTokenUsageSnapshot>,

    /// Measurements for all completed physical requests billed by this usage,
    /// including internal protocol-repair attempts. Kept as observations so
    /// aggregate rates pair each token numerator with its measured interval.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub performance: Vec<agena_domain::RequestPerformance>,
    /// The final physical request, before discarded attempts are added.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_performance: Option<agena_domain::RequestPerformance>,

    /// Explicit provider-reported cost and provenance. A recorded zero is
    /// distinguishable from a provider that returned no cost.
    pub recorded_cost: f64,
    pub recorded_cost_available: bool,
    /// Source-backed local estimate when the provider did not return cost.
    pub estimated_cost: f64,
    /// At least one token/model/tool price dimension could not be resolved.
    pub cost_estimate_incomplete: bool,

    /// Cost provenance after multiple physical attempts are billed together.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attempt_costs: Vec<CompletionAttemptCost>,

    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub billable_items: Vec<BillableUsageItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attributed_usage: Vec<AttributedCompletionUsage>,
}

/// Per-attempt cost breakdown retained when multiple physical requests are
/// aggregated into a single `CompletionUsage`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, Default, PartialEq)]
#[serde(default)]
pub struct CompletionAttemptCost {
    /// Provider-reported USD cost for this attempt.
    pub recorded_cost_usd: f64,
    /// Locally estimated USD cost for this attempt.
    pub estimated_cost_usd: f64,
    /// Number of unpriced requests represented by this attempt.
    pub unpriced_requests: u64,
}

fn is_zero(value: &u64) -> bool {
    *value == 0
}

impl CompletionUsage {
    /// Returns the token usage snapshot for the final physical request,
    /// falling back to the aggregate counts when `request_usage` is absent.
    pub fn request_usage_snapshot(&self) -> agena_domain::PromptTokenUsageSnapshot {
        self.request_usage
            .clone()
            .unwrap_or(agena_domain::PromptTokenUsageSnapshot {
                input_tokens: self.input_tokens,
                output_tokens: self.output_tokens,
                reasoning_tokens: self.reasoning_tokens,
                cache_write_tokens: self.cache_write_tokens,
                cache_read_tokens: self.cache_read_tokens,
            })
    }

    /// Returns the total tokens for this completion excluding nested
    /// `attributed_usage` entries.
    pub fn own_total_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.output_tokens)
            .saturating_add(self.reasoning_tokens)
            .saturating_add(self.cache_write_tokens)
            .saturating_add(self.cache_read_tokens)
            .saturating_add(self.other_tokens)
    }

    /// Returns total tokens across this completion and all nested
    /// `attributed_usage` entries.
    pub fn total_tokens(&self) -> u64 {
        self.attributed_usage
            .iter()
            .fold(self.own_total_tokens(), |total, item| {
                total.saturating_add(item.usage.total_tokens())
            })
    }

    /// Returns total prompt/cache-eligible input tokens (`input + cache_write + cache_read`)
    /// for this completion alone.
    pub fn own_cache_input_tokens(&self) -> u64 {
        self.input_tokens
            .saturating_add(self.cache_write_tokens)
            .saturating_add(self.cache_read_tokens)
    }

    /// Returns total prompt/cache-eligible input tokens across this completion
    /// and all nested `attributed_usage` entries.
    pub fn cache_input_tokens(&self) -> u64 {
        self.attributed_usage
            .iter()
            .fold(self.own_cache_input_tokens(), |total, item| {
                total.saturating_add(item.usage.cache_input_tokens())
            })
    }

    /// Returns `true` if any own token, request, cost, billable item, or
    /// performance observation is non-empty.
    pub fn has_own_usage(&self) -> bool {
        self.requests > 0
            || self.own_total_tokens() > 0
            || self.tool_use_tokens > 0
            || self.server_tool_use_requests > 0
            || !self.attempt_costs.is_empty()
            || self.recorded_cost_available
            || self.estimated_cost > 0.0
            || !self.billable_items.is_empty()
            || !self.performance.is_empty()
    }

    /// Best available cost for this request. Provider-recorded cost wins over
    /// the local estimate.
    pub fn own_effective_cost_usd(&self) -> f64 {
        if !self.attempt_costs.is_empty() {
            self.attempt_costs
                .iter()
                .map(|attempt| attempt.recorded_cost_usd + attempt.estimated_cost_usd)
                .sum()
        } else if self.recorded_cost_available {
            self.recorded_cost.max(0.0)
        } else if self.estimated_cost.is_finite() {
            self.estimated_cost.max(0.0)
        } else {
            0.0
        }
    }

    /// Best available cost across the outer completion and every nested
    /// provider-backed ordinary-tool request.
    pub fn effective_cost_usd(&self) -> f64 {
        self.attributed_usage
            .iter()
            .fold(self.own_effective_cost_usd(), |total, item| {
                total + item.usage.effective_cost_usd()
            })
    }

    fn add_own_assign(&mut self, additional: &Self) {
        if !self.attempt_costs.is_empty() || !additional.attempt_costs.is_empty() {
            self.capture_attempt_cost();
            if additional.attempt_costs.is_empty() && additional.has_own_usage() {
                self.attempt_costs
                    .push(additional.unattributed_attempt_cost());
            } else {
                self.attempt_costs
                    .extend_from_slice(&additional.attempt_costs);
            }
        }
        self.requests = self.requests.saturating_add(additional.requests);
        self.input_tokens = self.input_tokens.saturating_add(additional.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(additional.output_tokens);
        self.reasoning_tokens = self
            .reasoning_tokens
            .saturating_add(additional.reasoning_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(additional.cache_write_tokens);
        self.cache_write_5m_tokens = self
            .cache_write_5m_tokens
            .saturating_add(additional.cache_write_5m_tokens);
        self.cache_write_1h_tokens = self
            .cache_write_1h_tokens
            .saturating_add(additional.cache_write_1h_tokens);
        self.cache_read_tokens = self
            .cache_read_tokens
            .saturating_add(additional.cache_read_tokens);
        self.tool_use_tokens = self
            .tool_use_tokens
            .saturating_add(additional.tool_use_tokens);
        self.other_tokens = self.other_tokens.saturating_add(additional.other_tokens);
        self.cache_write_30m_tokens = self
            .cache_write_30m_tokens
            .saturating_add(additional.cache_write_30m_tokens);
        self.cache_write_12h_tokens = self
            .cache_write_12h_tokens
            .saturating_add(additional.cache_write_12h_tokens);
        self.server_tool_use_requests = self
            .server_tool_use_requests
            .saturating_add(additional.server_tool_use_requests);
        self.recorded_cost += additional.recorded_cost;
        self.recorded_cost_available |= additional.recorded_cost_available;
        self.estimated_cost += additional.estimated_cost;
        self.cost_estimate_incomplete |= additional.cost_estimate_incomplete;
        self.billable_items
            .extend(additional.billable_items.iter().cloned());
        self.performance.extend_from_slice(&additional.performance);
        self.request_performance = self.request_performance.or(additional.request_performance);
    }

    /// Snapshots the current unattributed cost into `attempt_costs` before
    /// merging additional physical attempts.
    pub fn capture_attempt_cost(&mut self) {
        if self.attempt_costs.is_empty() && self.has_own_usage() {
            self.attempt_costs.push(self.unattributed_attempt_cost());
        }
    }

    fn unattributed_attempt_cost(&self) -> CompletionAttemptCost {
        let mut attempt = CompletionAttemptCost::default();
        if self.recorded_cost_available {
            attempt.recorded_cost_usd = self.recorded_cost.max(0.0);
        } else {
            attempt.estimated_cost_usd = self.estimated_cost.max(0.0);
        }
        if self.cost_estimate_incomplete
            || (!self.recorded_cost_available
                && self.estimated_cost.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater))
        {
            attempt.unpriced_requests = self.requests.max(1);
        }
        attempt
    }

    /// Accumulates `additional` own usage and nested `attributed_usage` into `self`.
    pub fn add_assign(&mut self, additional: &Self) {
        self.add_own_assign(additional);
        self.attributed_usage
            .extend(additional.attributed_usage.iter().cloned());
    }

    /// Collapse nested requests into one aggregate without double-counting
    /// informational subset fields.
    pub fn flattened(&self) -> Self {
        let mut total = self.clone();
        total.attributed_usage.clear();
        for attributed in &self.attributed_usage {
            total.add_own_assign(&attributed.usage.flattened());
        }
        total
    }

    /// Computes the incremental usage delta from `earlier` to `self`,
    /// saturating counters at zero and deduplicating performance samples.
    pub fn saturating_sub(&self, earlier: &Self) -> Self {
        // Observations are normally appended to a running aggregate. Match
        // individual occurrences as well, so identical-duration requests
        // remain distinct samples and reordered billing merges do not repeat
        // measurements already reported by an earlier delta.
        let mut remaining = earlier.performance.clone();
        let performance = self
            .performance
            .iter()
            .copied()
            .filter(|sample| {
                if let Some(index) = remaining.iter().position(|previous| previous == sample) {
                    remaining.remove(index);
                    false
                } else {
                    true
                }
            })
            .collect::<Vec<_>>();
        let request_performance = (!performance.is_empty())
            .then_some(self.request_performance)
            .flatten();
        let attributed_usage = self
            .attributed_usage
            .iter()
            .enumerate()
            .filter_map(|(index, item)| {
                let usage = earlier
                    .attributed_usage
                    .get(index)
                    .filter(|previous| attributed_identity(previous) == attributed_identity(item))
                    .map_or_else(
                        || (*item.usage).clone(),
                        |previous| item.usage.saturating_sub(previous.usage.as_ref()),
                    );
                usage.has_own_usage().then(|| AttributedCompletionUsage {
                    provider_id: item.provider_id.clone(),
                    model_id: item.model_id.clone(),
                    operation: item.operation.clone(),
                    request_id: item.request_id.clone(),
                    usage: Box::new(usage),
                })
            })
            .collect();
        Self {
            requests: self.requests.saturating_sub(earlier.requests),
            input_tokens: self.input_tokens.saturating_sub(earlier.input_tokens),
            output_tokens: self.output_tokens.saturating_sub(earlier.output_tokens),
            reasoning_tokens: self
                .reasoning_tokens
                .saturating_sub(earlier.reasoning_tokens),
            cache_write_tokens: self
                .cache_write_tokens
                .saturating_sub(earlier.cache_write_tokens),
            cache_write_5m_tokens: self
                .cache_write_5m_tokens
                .saturating_sub(earlier.cache_write_5m_tokens),
            cache_write_1h_tokens: self
                .cache_write_1h_tokens
                .saturating_sub(earlier.cache_write_1h_tokens),
            cache_read_tokens: self
                .cache_read_tokens
                .saturating_sub(earlier.cache_read_tokens),
            tool_use_tokens: self.tool_use_tokens.saturating_sub(earlier.tool_use_tokens),
            other_tokens: self.other_tokens.saturating_sub(earlier.other_tokens),
            cache_write_30m_tokens: self
                .cache_write_30m_tokens
                .saturating_sub(earlier.cache_write_30m_tokens),
            cache_write_12h_tokens: self
                .cache_write_12h_tokens
                .saturating_sub(earlier.cache_write_12h_tokens),
            server_tool_use_requests: self
                .server_tool_use_requests
                .saturating_sub(earlier.server_tool_use_requests),
            attempt_costs: if self.attempt_costs.starts_with(&earlier.attempt_costs) {
                self.attempt_costs[earlier.attempt_costs.len()..].to_vec()
            } else {
                self.attempt_costs.clone()
            },
            recorded_cost: (self.recorded_cost - earlier.recorded_cost).max(0.0),
            recorded_cost_available: self.recorded_cost_available,
            estimated_cost: (self.estimated_cost - earlier.estimated_cost).max(0.0),
            cost_estimate_incomplete: self.cost_estimate_incomplete,
            // Provider streaming usage does not expose a reliable incremental
            // billable-unit delta; only terminal observations carry these.
            billable_items: if earlier.billable_items.is_empty() {
                self.billable_items.clone()
            } else {
                Vec::new()
            },
            attributed_usage,
            request_usage: self.request_usage.clone(),
            performance,
            request_performance,
        }
    }
}

#[cfg(test)]
#[path = "usage_performance_tests.rs"]
mod usage_performance_tests;

fn attributed_identity(item: &AttributedCompletionUsage) -> (&str, &str, &str, Option<&str>) {
    (
        item.provider_id.as_str(),
        item.model_id.as_str(),
        item.operation.as_str(),
        item.request_id.as_deref(),
    )
}

/// A provider-native artifact made available while a completion is streaming.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderNativeToolArtifact {
    pub uri: String,
    pub mime: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
}

/// A direct image operation requested through the provider runtime port.
///
/// This is deliberately separate from conversation-scoped provider-native
/// tool events: callers receive a terminal image result from the adapter and
/// never rely on a later model turn deciding to invoke `image_generation`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProviderImageOperation {
    Generate,
    Edit,
}

/// Route/adapter capabilities for the direct image runtime port.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderImageCapabilities {
    pub generate: bool,
    pub edit: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub accepted_input_mime_types: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_input_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_input_images: Option<u32>,
}

impl ProviderImageCapabilities {
    pub fn supports(&self, operation: ProviderImageOperation) -> bool {
        match operation {
            ProviderImageOperation::Generate => self.generate,
            ProviderImageOperation::Edit => self.edit,
        }
    }
}

/// A validated, in-memory image input crossing the provider boundary.
///
/// Local paths and remote URLs are intentionally absent. The host must apply
/// path permissions, size limits, MIME/signature checks, and base64 decoding
/// before constructing this value, so adapters never acquire ambient file or
/// network access through the image API.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderImageInput {
    pub mime: String,
    pub data_base64: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    pub size_bytes: u64,
    pub sha256: String,
}

/// A direct image request executed by the selected provider/model route.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderImageRequest {
    pub operation: ProviderImageOperation,
    pub prompt: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub inputs: Vec<ProviderImageInput>,
    #[serde(
        default,
        skip_serializing_if = "ProviderHostedImageGenerationConfig::is_empty"
    )]
    pub options: ProviderHostedImageGenerationConfig,
}

/// Terminal output from a direct provider image request. Artifacts may still
/// contain provider data URLs at this boundary; the host is responsible for
/// copying every image into its managed artifact store before exposing it to
/// a plugin or user-facing tool.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProviderImageResponse {
    pub provider_id: ProviderId,
    pub model: ModelId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub revised_prompt: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub artifacts: Vec<ProviderNativeToolArtifact>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<CompletionUsage>,
}

/// One normalized search result emitted by a provider-native tool.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProviderNativeToolSearchResult {
    pub title: String,
    pub uri: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub score: Option<f32>,
}

/// Presentation-safe output emitted by a provider-native tool.
///
/// This intentionally represents provider output rather than core message
/// parts. Session orchestration maps it into its persisted presentation model.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProviderNativeToolOutputBlock {
    Text {
        text: String,
    },
    SearchResults {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        query: Option<String>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        results: Vec<ProviderNativeToolSearchResult>,
    },
    Media {
        mime_type: String,
        artifact: ProviderNativeToolArtifact,
    },
}

/// A normalized event in a streaming provider completion.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CompletionStreamEvent {
    /// Incremental assistant text chunk.
    TextDelta {
        provider_id: ProviderId,
        model: agena_domain::ModelId,
        delta: String,
    },
    /// Incremental assistant reasoning/thinking chunk.
    ThinkingDelta {
        provider_id: ProviderId,
        model: agena_domain::ModelId,
        delta: String,
    },
    /// Incremental JSON arguments delta for a streamed tool call.
    ToolCallDelta {
        provider_id: ProviderId,
        model: agena_domain::ModelId,
        stream_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default)]
        arguments_delta: String,
    },
    /// Complete or partial argument snapshot for a streamed tool call.
    ToolCallSnapshot {
        provider_id: ProviderId,
        model: agena_domain::ModelId,
        stream_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
        #[serde(default)]
        arguments_json: String,
        /// The supplied arguments are final, including an intentional empty object.
        #[serde(default, skip_serializing_if = "is_false")]
        authoritative: bool,
    },
    /// Notification that a provider-native hosted or harness tool call began.
    ProviderNativeToolCallStarted {
        provider_id: ProviderId,
        model: agena_domain::ModelId,
        stream_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        invocation: agena_domain::ToolInvocation,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        title: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        raw: Option<serde_json::Value>,
    },
    /// Terminal result of a provider-native hosted or harness tool call.
    ProviderNativeToolCallCompleted {
        provider_id: ProviderId,
        model: agena_domain::ModelId,
        stream_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        invocation: agena_domain::ToolInvocation,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        title: String,
        summary: String,
        /// Authoritative hosted-operation failure. A terminal item can fail
        /// while the surrounding model response completes successfully.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        failure: Option<Box<agena_failure::Failure>>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        output_text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        blocks: Vec<ProviderNativeToolOutputBlock>,
        #[serde(default, skip_serializing_if = "agena_domain::ToolOutput::is_empty")]
        details: agena_domain::ToolOutput,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        raw: Option<serde_json::Value>,
    },
    /// Terminal completion metadata emitted when the provider stream finishes.
    Completed {
        provider_id: ProviderId,
        model: agena_domain::ModelId,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        finish_reason: Option<CompletionFinishReason>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        usage: Option<CompletionUsage>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        provider_metadata: Option<serde_json::Value>,
        /// OpenAI Responses `response.end_turn`: the model's own statement
        /// that its turn is (or is not) finished. `Some(false)` means the
        /// model explicitly asked to keep working — the agent loop should
        /// request another model turn even when no tool call was emitted.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        end_turn: Option<bool>,
    },
    /// A retryable provider failure observed while streaming this completion.
    /// The provider layer schedules a retry internally; this event is a live
    /// notification so the runtime can persist backoff progress on the ordinary
    /// error Part without waiting for the final outcome.
    ProviderRetry {
        provider_id: ProviderId,
        model: agena_domain::ModelId,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        message: String,
        /// Zero-based retry counter at the provider retry loop.
        retry_index: u32,
        /// One-based upcoming retry number within this retry phase.
        attempt: u32,
        /// Maximum retries for this retry phase (excludes the initial request).
        max_retries: u32,
        delay_ms: u64,
    },
    /// A scheduled retry has left backoff and is about to call the provider.
    /// Bookkeeping only: this is not completion content or replay history.
    ProviderRetryStarted {
        provider_id: ProviderId,
        model: agena_domain::ModelId,
    },
}

/// Provider-ready attachment category, independent of core message storage.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CompletionInputAttachmentKind {
    Image,
    Audio,
    Video,
    Pdf,
    File,
}

/// Provider-ready source for an input attachment.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CompletionInputAttachmentSource {
    Url {
        url: String,
    },
    DataUrl {
        url: String,
    },
    Base64 {
        data: String,
    },
    ProviderData {
        route: String,
        data: String,
    },
    FileId {
        id: String,
    },
    LocalPath {
        path: String,
    },
    /// The bytes are gone and cannot be recovered for the current route: a
    /// provider-hosted upload from a route that is no longer selected, an
    /// expired remote file, or a blob that no longer belongs to this
    /// conversation. It is never delivered as media; the request carries a
    /// textual placeholder instead so history stays replayable.
    Unavailable {
        #[serde(default, skip_serializing_if = "String::is_empty")]
        reason: String,
    },
}

/// An attachment projected for a provider completion request.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CompletionInputAttachment {
    pub kind: CompletionInputAttachmentKind,
    pub mime: String,
    pub source: CompletionInputAttachmentSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_ms: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_count: Option<u32>,
}

/// A flat provider-ready part of a conversation input message.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum CompletionInputPart {
    Text {
        text: String,
    },
    /// Assistant reasoning preserved for providers that replay a dedicated
    /// reasoning field alongside visible content.
    Reasoning {
        text: String,
    },
    /// A system-authored notice delivered to the model (the projection of a
    /// background-operation notification). Kept distinct from [`Self::Text`] so
    /// a notification can never be mistaken for the assistant's own reply —
    /// the role leak that surfaced notification JSON as assistant output.
    /// Adapters render it as a mid-conversation `system` message where the
    /// protocol supports one, and as in-conversation text elsewhere.
    SystemMessage {
        text: String,
    },
    Attachment {
        attachment: CompletionInputAttachment,
    },
    ToolCall {
        id: String,
        function: ModelToolFunction,
        arguments_json: String,
    },
    ToolResult {
        tool_call_id: String,
        function: ModelToolFunction,
        #[serde(default)]
        arguments_json: String,
        #[serde(default)]
        status: CompletionInputToolResultStatus,
        output_json: String,
        /// Actual media returned by this tool, distinct from local references.
        /// Adapters choose native tool-result blocks or ordinary media input.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        attachments: Vec<CompletionInputAttachment>,
    },
}

/// Closed model function identity. Execution-tool keys cannot inhabit this
/// type. Control functions are consumed by their runtime owner, never replayed
/// as execution history.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum ModelToolFunction {
    Gateway(agena_domain::ToolApiFunction),
    ApproveAction,
    BlockAction,
}

impl ModelToolFunction {
    pub fn from_function_name(name: &str) -> Option<Self> {
        if let Some(function) = agena_domain::ToolApiFunction::from_function_name(name) {
            return Some(Self::Gateway(function));
        }
        match name {
            agena_domain::APPROVE_ACTION_FUNCTION => Some(Self::ApproveAction),
            agena_domain::BLOCK_ACTION_FUNCTION => Some(Self::BlockAction),
            _ => None,
        }
    }

    pub fn function_name(&self) -> &'static str {
        match self {
            Self::Gateway(function) => function.function_name(),
            Self::ApproveAction => agena_domain::APPROVE_ACTION_FUNCTION,
            Self::BlockAction => agena_domain::BLOCK_ACTION_FUNCTION,
        }
    }

    pub fn gateway_function(&self) -> Option<agena_domain::ToolApiFunction> {
        match self {
            Self::Gateway(function) => Some(*function),
            Self::ApproveAction | Self::BlockAction => None,
        }
    }
}

impl serde::Serialize for ModelToolFunction {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(self.function_name())
    }
}

impl<'de> serde::Deserialize<'de> for ModelToolFunction {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let name = String::deserialize(deserializer)?;
        Self::from_function_name(&name).ok_or_else(|| {
            serde::de::Error::custom(format!("unsupported model protocol function {name:?}"))
        })
    }
}

impl From<agena_domain::ToolApiFunction> for ModelToolFunction {
    fn from(value: agena_domain::ToolApiFunction) -> Self {
        Self::Gateway(value)
    }
}

/// Terminal state of a Tool API result replayed into a provider request.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum CompletionInputToolResultStatus {
    #[default]
    Completed,
    Failed,
    Cancelled,
}

/// Provider-specific replay state associated with one prior assistant message.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct CompletionInputProviderState {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_reasoning_field: Option<agena_domain::AssistantReasoningField>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_id: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub gemini_thought_signatures: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub anthropic_thinking_blocks: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub openai_reasoning_items: Vec<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub openai_chat_reasoning_details: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub copilot_reasoning_opaque: Option<String>,
}

impl CompletionInputProviderState {
    pub fn is_empty(&self) -> bool {
        self.assistant_reasoning_field.is_none()
            && self.response_id.is_none()
            && self.gemini_thought_signatures.is_empty()
            && self.anthropic_thinking_blocks.is_empty()
            && self.openai_reasoning_items.is_empty()
            && self.openai_chat_reasoning_details.is_none()
            && self.copilot_reasoning_opaque.is_none()
    }
}

/// A single provider-ready conversation message.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CompletionInputRun {
    pub role: agena_domain::Role,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub parts: Vec<CompletionInputPart>,
    #[serde(
        default,
        skip_serializing_if = "CompletionInputProviderState::is_empty"
    )]
    pub provider_state: CompletionInputProviderState,
}

impl CompletionInputRun {
    /// Best-effort plain-text rendering for providers that accept only text.
    /// This is intentionally defined on the provider contract so adapters do
    /// not need to reach back into core message storage for their fallback.
    pub fn as_text_lossy(&self) -> String {
        self.parts
            .iter()
            .map(|part| match part {
                CompletionInputPart::Text { text } => text.clone(),
                CompletionInputPart::Reasoning { text } => text.clone(),
                CompletionInputPart::SystemMessage { text } => text.clone(),
                CompletionInputPart::Attachment { attachment } => attachment_text_hint(attachment),
                CompletionInputPart::ToolCall { id, function, .. } => {
                    format!("[tool_call:{}:{id}]", function.function_name())
                }
                CompletionInputPart::ToolResult { tool_call_id, .. } => {
                    format!("[tool_result:{tool_call_id}]")
                }
            })
            .filter(|text| !text.trim().is_empty())
            .collect::<Vec<_>>()
            .join("")
    }
}

/// Complete provider execution request. Persisted core messages are projected
/// into [`CompletionInputRun`] at the session boundary before this value
/// is constructed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CompletionRequest {
    pub model: ModelId,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub system: Option<String>,
    #[serde(rename = "messages")]
    pub turns: Vec<CompletionInputRun>,
    #[serde(default, skip_serializing_if = "Vec::is_empty", rename = "tools")]
    pub tool_api_functions: Vec<ToolApiDefinition>,
    #[serde(default, skip_serializing_if = "ProviderNativeToolsConfig::is_empty")]
    pub provider_native_tools: ProviderNativeToolsConfig,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disable_tools: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_cache_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous_response_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt_window_generation: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_compaction: Option<ProviderCompactionContext>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub stop_sequences: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seed: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingRequest>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verbosity: Option<String>,
    /// Model capability for adapters whose wire protocol supports requesting
    /// multiple tool calls. It is not a local execution policy.
    #[serde(skip)]
    pub model_supports_parallel_tool_calls: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub response_format: Option<ResponseFormat>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub responses_api_metadata: Option<ResponsesApiRequestMetadata>,
    #[serde(
        default,
        skip_serializing_if = "ModelSpeedModeRequestOverride::is_empty"
    )]
    pub request_override: ModelSpeedModeRequestOverride,
}

fn attachment_text_hint(attachment: &CompletionInputAttachment) -> String {
    let label = attachment
        .filename
        .as_deref()
        .or(attachment.title.as_deref())
        .or(match &attachment.source {
            CompletionInputAttachmentSource::Url { url }
            | CompletionInputAttachmentSource::DataUrl { url } => Some(url.as_str()),
            CompletionInputAttachmentSource::Base64 { .. } => Some("base64"),
            CompletionInputAttachmentSource::ProviderData { .. } => Some("provider-bound media"),
            CompletionInputAttachmentSource::FileId { id } => Some(id.as_str()),
            CompletionInputAttachmentSource::LocalPath { path } => Some(path.as_str()),
            CompletionInputAttachmentSource::Unavailable { .. } => None,
        })
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(match attachment.kind {
            CompletionInputAttachmentKind::Image => "image",
            CompletionInputAttachmentKind::Audio => "audio",
            CompletionInputAttachmentKind::Video => "video",
            CompletionInputAttachmentKind::Pdf => "document",
            CompletionInputAttachmentKind::File => "file",
        });
    let prefix = match attachment.kind {
        CompletionInputAttachmentKind::Image => "image",
        CompletionInputAttachmentKind::Audio => "audio",
        CompletionInputAttachmentKind::Video => "video",
        CompletionInputAttachmentKind::Pdf => "document",
        CompletionInputAttachmentKind::File => "file",
    };
    format!("[{prefix}:{label}]")
}

/// A completed provider generation before session-specific processing.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct CompletionResponse {
    pub provider_id: ProviderId,
    pub model: agena_domain::ModelId,
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finish_reason: Option<CompletionFinishReason>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tool_calls: Vec<CompletionToolCall>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<CompletionUsage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_metadata: Option<serde_json::Value>,
}

/// Instructs a provider to produce output in a specific portable format.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ResponseFormat {
    Text,
    JsonObject,
    JsonSchema {
        name: String,
        schema: serde_json::Value,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        strict: Option<bool>,
    },
}

/// Cross-provider metadata used by the OpenAI Responses protocol family.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResponsesApiRequestMetadata {
    pub installation_id: String,
    pub session_id: String,
    pub thread_id: String,
    pub turn_id: String,
    pub window_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent_thread_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_header: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_kind: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub turn_started_at_unix_ms: Option<i64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub extra: BTreeMap<String, String>,
}

impl ResponsesApiRequestMetadata {
    pub fn session_headers(&self) -> BTreeMap<String, String> {
        BTreeMap::from([
            ("session-id".to_owned(), self.session_id.clone()),
            ("thread-id".to_owned(), self.thread_id.clone()),
        ])
    }
}

/// Opaque provider-native compacted output, persisted separately from messages.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProviderCompactionOutput {
    OpenAiResponses { items: Vec<serde_json::Value> },
}

impl ProviderCompactionOutput {
    pub fn is_empty(&self) -> bool {
        match self {
            Self::OpenAiResponses { items } => items.is_empty(),
        }
    }

    /// A successful HTTP envelope or ordinary assistant message is not proof
    /// of compaction. Never replace history without an actual native checkpoint.
    pub fn has_checkpoint(&self) -> bool {
        match self {
            Self::OpenAiResponses { items } => {
                items.iter().all(serde_json::Value::is_object)
                    && items.iter().any(|item| {
                        item.get("type").and_then(serde_json::Value::as_str) == Some("compaction")
                            && item
                                .get("encrypted_content")
                                .and_then(serde_json::Value::as_str)
                                .is_some_and(|content| !content.trim().is_empty())
                    })
            }
        }
    }
}

/// Opaque provider-native compacted input replayed on a later completion.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ProviderCompactionContext {
    OpenAiResponses { items: Vec<serde_json::Value> },
}

/// Whether a provider stream may be safely resumed by replaying its prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StreamResumePolicy {
    Disabled,
    ReplaySafePrefix,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Kind of a provider native tool.
pub enum ProviderNativeToolKind {
    WebSearch,
    FileSearch,
    CodeExecution,
    ImageGeneration,
    Computer,
    Bash,
    TextEditor,
    UrlContext,
    RemoteMcp,
}

/// The category of a process-local harness selected for a provider-native
/// tool. The harness implementation itself belongs to runtime configuration;
/// this value only identifies the provider-facing binding.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderNativeToolHarnessKind {
    Browser,
    Shell,
    Editor,
}

/// A stable reference from a provider-native tool to a configured local
/// harness. It intentionally carries no runtime handle or harness settings.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderNativeToolHarnessRef {
    pub kind: ProviderNativeToolHarnessKind,
    pub name: String,
}

/// Provider-native tool to local-harness bindings for one model route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderNativeToolHarnessBindings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub computer: Option<ProviderNativeToolHarnessRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bash: Option<ProviderNativeToolHarnessRef>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text_editor: Option<ProviderNativeToolHarnessRef>,
}

/// Provider-hosted URL-context settings for one model route. These values are
/// sent to provider APIs and contain no process-local harness configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderHostedUrlContextConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_urls: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_options: Option<serde_json::Value>,
}

impl ProviderHostedUrlContextConfig {
    pub fn is_empty(&self) -> bool {
        self.max_urls.is_none() && self.provider_options.is_none()
    }
}

/// Provider-hosted web-search settings for one model route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderHostedWebSearchConfig {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub allowed_domains: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_domains: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub freshness: Option<ProviderNativeToolFreshness>,
    #[serde(
        default,
        skip_serializing_if = "ProviderNativeToolUserLocationConfig::is_empty"
    )]
    pub user_location: ProviderNativeToolUserLocationConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_results: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub search_context_size: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_options: Option<serde_json::Value>,
}

impl ProviderHostedWebSearchConfig {
    pub fn is_empty(&self) -> bool {
        self.allowed_domains.is_empty()
            && self.blocked_domains.is_empty()
            && self.freshness.is_none()
            && self.user_location.is_empty()
            && self.max_results.is_none()
            && self.search_context_size.is_none()
            && self.provider_options.is_none()
    }
}

/// Provider-hosted file-search settings for one model route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderHostedFileSearchConfig {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub vector_store_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_results: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub include_results: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_options: Option<serde_json::Value>,
}

impl ProviderHostedFileSearchConfig {
    pub fn is_empty(&self) -> bool {
        self.vector_store_ids.is_empty()
            && self.max_results.is_none()
            && self.include_results.is_none()
            && self.provider_options.is_none()
    }
}

/// Provider-hosted code-execution container selection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct HostedCodeExecutionContainerConfig {
    #[serde(rename = "type", skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_limit: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub file_ids: Vec<String>,
}

impl HostedCodeExecutionContainerConfig {
    pub fn is_empty(&self) -> bool {
        self.kind.is_none()
            && self.id.is_none()
            && self.memory_limit.is_none()
            && self.file_ids.is_empty()
    }
}

/// Provider-hosted code-execution settings for one model route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderHostedCodeExecutionConfig {
    #[serde(
        default,
        skip_serializing_if = "HostedCodeExecutionContainerConfig::is_empty"
    )]
    pub container: HostedCodeExecutionContainerConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_options: Option<serde_json::Value>,
}

impl ProviderHostedCodeExecutionConfig {
    pub fn is_empty(&self) -> bool {
        self.container.is_empty() && self.provider_options.is_none()
    }
}

/// Provider-hosted image-generation settings for one model route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderHostedImageGenerationConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub background: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub size: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quality: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub moderation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub provider_options: Option<serde_json::Value>,
}

impl ProviderHostedImageGenerationConfig {
    pub fn is_empty(&self) -> bool {
        self.background.is_none()
            && self.size.is_none()
            && self.quality.is_none()
            && self.moderation.is_none()
            && self.provider_options.is_none()
    }
}

impl ProviderNativeToolHarnessBindings {
    pub const fn is_empty(&self) -> bool {
        self.computer.is_none() && self.bash.is_none() && self.text_editor.is_none()
    }

    pub fn binding_for(
        &self,
        tool: ProviderNativeToolKind,
    ) -> Option<&ProviderNativeToolHarnessRef> {
        match tool {
            ProviderNativeToolKind::Computer => self.computer.as_ref(),
            ProviderNativeToolKind::Bash => self.bash.as_ref(),
            ProviderNativeToolKind::TextEditor => self.text_editor.as_ref(),
            _ => None,
        }
    }
}

impl ProviderNativeToolKind {
    pub const ALL: [Self; 9] = [
        Self::WebSearch,
        Self::FileSearch,
        Self::CodeExecution,
        Self::ImageGeneration,
        Self::Computer,
        Self::Bash,
        Self::TextEditor,
        Self::UrlContext,
        Self::RemoteMcp,
    ];
    pub const fn config_key(self) -> &'static str {
        match self {
            Self::WebSearch => "web_search",
            Self::FileSearch => "file_search",
            Self::CodeExecution => "code_execution",
            Self::ImageGeneration => "image_generation",
            Self::Computer => "computer",
            Self::Bash => "bash",
            Self::TextEditor => "text_editor",
            Self::UrlContext => "url_context",
            Self::RemoteMcp => "remote_mcp",
        }
    }
    pub const fn supports_route(self, route: ProviderNativeToolRoute) -> bool {
        match self {
            Self::WebSearch => matches!(
                route,
                ProviderNativeToolRoute::Disabled
                    | ProviderNativeToolRoute::Plugin
                    | ProviderNativeToolRoute::ProviderHosted
            ),
            Self::FileSearch | Self::CodeExecution | Self::ImageGeneration | Self::UrlContext => {
                matches!(
                    route,
                    ProviderNativeToolRoute::Disabled | ProviderNativeToolRoute::ProviderHosted
                )
            }
            Self::Computer | Self::Bash | Self::TextEditor => matches!(
                route,
                ProviderNativeToolRoute::Disabled | ProviderNativeToolRoute::ProviderHarness
            ),
            Self::RemoteMcp => matches!(
                route,
                ProviderNativeToolRoute::Disabled | ProviderNativeToolRoute::ProviderConnector
            ),
        }
    }
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(test)]
mod model_function_boundary_tests {
    use super::*;

    #[test]
    fn execution_names_cannot_be_model_function_identities() {
        for name in ["fs.read", "agena.fs.read", "shell.exec", "other_function"] {
            assert!(ModelToolFunction::from_function_name(name).is_none());
            assert!(serde_json::from_value::<ModelToolFunction>(serde_json::json!(name)).is_err());
        }
        for function in agena_domain::ToolApiFunction::ALL {
            let model = ModelToolFunction::from(function);
            let value = serde_json::to_value(&model).unwrap();
            assert_eq!(value, function.function_name());
            assert_eq!(
                serde_json::from_value::<ModelToolFunction>(value).unwrap(),
                model
            );
        }
    }
}
