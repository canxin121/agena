use super::{BTreeMap, Deserialize, ProviderAuthConfig, ResolvedProviderAdapterConfig, Serialize};
use agena_provider::{ProviderNetworkConfig, ResolvedProviderModelConfig};

/// Opaque client preferences. Runtime and storage preserve this document;
/// clients validate and interpret their own entries.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct UiConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub locale: Option<String>,
    #[serde(flatten)]
    pub preferences: BTreeMap<String, serde_json::Value>,
}

/// Runtime identity settings that affect provider request headers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
pub struct RuntimeConfig {
    pub providers: RuntimeProvidersConfig,
    /// Shared model for short, tool-free background tasks. Unset uses the
    /// current session's model without changing its selection or transcript.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub auxiliary_model: Option<agena_domain::ModelSelectionConfig>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
/// Resolved runtime provider settings.
pub struct RuntimeProvidersConfig {
    pub client_versions: ProviderClientVersionSettings,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
/// Preferred client versions for built-in providers.
pub struct ProviderClientVersionSettings {
    pub codex: String,
    pub claude: String,
    pub gemini: String,
    /// Whether Runtime should periodically refresh these versions from npm.
    /// Explicit values provide the initial version until the next refresh.
    pub auto_update: bool,
}

impl Default for ProviderClientVersionSettings {
    fn default() -> Self {
        let defaults = agena_provider::ProviderClientVersions::default();
        Self {
            codex: defaults.codex,
            claude: defaults.claude,
            gemini: defaults.gemini,
            auto_update: true,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Action taken when a session tree reaches a configured cumulative budget limit.
pub enum BudgetExceedAction {
    #[default]
    Block,
    Pause,
    ThrottleSubagents,
}

/// Backwards-compatible alias for [`BudgetExceedAction`].
pub type CodexRolloutBudgetAction = BudgetExceedAction;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
/// Rollout budget limit and scheduling policy for Codex-compatible model runs.
pub struct CodexRolloutBudgetConfig {
    /// Maximum cumulative rollout budget units allowed per root session tree.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_units: Option<f64>,
    pub on_exceed: CodexRolloutBudgetAction,
    /// Active subagent concurrency cap enforced when `on_exceed` is `throttle_subagents`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_concurrency_cap: Option<usize>,
}

impl PartialEq for CodexRolloutBudgetConfig {
    fn eq(&self, other: &Self) -> bool {
        self.max_units.map(f64::to_bits) == other.max_units.map(f64::to_bits)
            && self.on_exceed == other.on_exceed
            && self.subagent_concurrency_cap == other.subagent_concurrency_cap
    }
}

impl Eq for CodexRolloutBudgetConfig {}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
/// Native session-tree budget and concurrency guardrails for subagents and Agent Teams.
pub struct SubagentBudgetConfig {
    /// Maximum concurrent running subagents/teammates allowed in one root session tree.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_active_subagents: Option<usize>,
    /// Maximum cumulative total tokens allowed across the root session tree (lead + all subagents).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tree_tokens: Option<u64>,
    /// Maximum cumulative estimated cost in micro-USD across the root session tree.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tree_cost_microusd: Option<u64>,
    /// Maximum cumulative rollout budget units allowed across the root session tree.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_rollout_units: Option<f64>,
    /// Policy enforced once a cumulative tree budget limit is reached.
    pub on_exceed: BudgetExceedAction,
    /// Active subagent concurrency cap enforced when `on_exceed` is `throttle_subagents`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub throttled_concurrency_cap: Option<usize>,
}

impl SubagentBudgetConfig {
    pub fn has_cumulative_limit(&self) -> bool {
        self.max_tree_tokens.is_some()
            || self.max_tree_cost_microusd.is_some()
            || self.max_rollout_units.is_some()
    }
}

impl PartialEq for SubagentBudgetConfig {
    fn eq(&self, other: &Self) -> bool {
        self.max_active_subagents == other.max_active_subagents
            && self.max_tree_tokens == other.max_tree_tokens
            && self.max_tree_cost_microusd == other.max_tree_cost_microusd
            && self.max_rollout_units.map(f64::to_bits) == other.max_rollout_units.map(f64::to_bits)
            && self.on_exceed == other.on_exceed
            && self.throttled_concurrency_cap == other.throttled_concurrency_cap
    }
}

impl Eq for SubagentBudgetConfig {}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
/// Resolved session configuration.
pub struct SessionConfig {
    pub compaction: SessionCompactionConfig,
    pub auto_title: SessionAutoTitleConfig,
    /// Cap on model turns within one stable run. `0` means unlimited;
    /// `None` falls back to `DEFAULT_MAX_MODEL_TURNS` (500).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_turns: Option<usize>,
    /// Optional Codex rollout budget cap and scheduling action.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub codex_rollout_budget: Option<CodexRolloutBudgetConfig>,
    /// Native session-tree subagent/team budget and concurrency guardrails.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub subagent_budget: Option<SubagentBudgetConfig>,
}

/// Automatic title scheduling, counted in user messages rather than model turns.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SessionAutoTitleConfig {
    pub enabled: bool,
    pub message_interval: u64,
    pub cooldown_seconds: u64,
}

impl Default for SessionAutoTitleConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            message_interval: 5,
            cooldown_seconds: 300,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
/// Resolved session compaction configuration.
pub struct SessionCompactionConfig {
    pub auto: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reserved_tokens: Option<u32>,
}

impl Default for SessionCompactionConfig {
    fn default() -> Self {
        Self {
            auto: true,
            reserved_tokens: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
/// Resolved configuration of one provider.
pub struct ResolvedProviderConfig {
    pub enabled: bool,
    pub auth: ProviderAuthConfig,
    pub network: ProviderNetworkConfig,
    pub adapters: BTreeMap<String, ResolvedProviderAdapterConfig>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub models: BTreeMap<String, ResolvedProviderModelConfig>,
}
