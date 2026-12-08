//! Provider request and discovery rules independent of credential resolution.

use std::collections::{BTreeMap, BTreeSet};

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::{
    OpenAiResponsesBackendConfig, ProviderCapabilityFamilyConfig, ProviderProtocolPathsConfig,
};

/// Wire-profile variant for OpenAI-compatible adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OpenAiDialectProfile {
    Standard,
    GithubCopilot,
}

/// Wire-profile variant for Anthropic-compatible adapters.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AnthropicDialectProfile {
    Standard,
    GithubCopilot,
}

/// Transport driver controlling how requests reach an upstream gateway.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GatewayDriverKind {
    Direct,
    GitlabDuo,
}

/// JSON field name used to serialize the output token limit on OpenAI-style requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TokenLimitField {
    MaxCompletionTokens,
    MaxTokens,
}

/// Strategy for passing prompt-cache affinity hints on outbound requests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PromptCacheMode {
    Auto,
    BodyKey,
    XSessionAffinity,
    XGrokConvId,
    CopilotCacheControl,
    None,
}

/// Response parsing format expected from a provider's model-listing endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum ModelListFormat {
    Standard,
    ClineRecommended,
    CodexModels,
    CopilotFiltered,
}

/// Protocol-level request and header shaping rules applied by an adapter dialect.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct DialectRequestRules {
    pub force_stream: Option<bool>,
    pub require_instructions: Option<bool>,
    pub strip_fields: Vec<String>,
    pub token_limit_field: Option<TokenLimitField>,
    pub include_stream_usage: Option<bool>,
    pub prompt_cache_mode: Option<PromptCacheMode>,
    pub supports_compact: Option<bool>,
    pub supports_hosted_tools: Option<bool>,
    pub inline_media_only: Option<bool>,
    pub eager_tool_streaming: Option<bool>,
    pub static_headers: BTreeMap<String, String>,
    pub initiator_header: Option<String>,
    pub vision_header: Option<String>,
    pub session_id_header: Option<String>,
    pub thread_id_header: Option<String>,
    pub model_list_format: Option<ModelListFormat>,
}

impl DialectRequestRules {
    /// Merges `override_rules` on top of `self`, unioning `strip_fields` and
    /// overlaying `static_headers` and scalar options.
    pub fn merge_over(&self, override_rules: &Self) -> Self {
        let mut seen = BTreeSet::new();
        let strip_fields = self
            .strip_fields
            .iter()
            .chain(&override_rules.strip_fields)
            .filter(|field| seen.insert(field.as_str()))
            .cloned()
            .collect();
        let mut static_headers = self.static_headers.clone();
        static_headers.extend(override_rules.static_headers.clone());
        Self {
            force_stream: override_rules.force_stream.or(self.force_stream),
            require_instructions: override_rules
                .require_instructions
                .or(self.require_instructions),
            strip_fields,
            token_limit_field: override_rules.token_limit_field.or(self.token_limit_field),
            include_stream_usage: override_rules
                .include_stream_usage
                .or(self.include_stream_usage),
            prompt_cache_mode: override_rules.prompt_cache_mode.or(self.prompt_cache_mode),
            supports_compact: override_rules.supports_compact.or(self.supports_compact),
            supports_hosted_tools: override_rules
                .supports_hosted_tools
                .or(self.supports_hosted_tools),
            inline_media_only: override_rules.inline_media_only.or(self.inline_media_only),
            eager_tool_streaming: override_rules
                .eager_tool_streaming
                .or(self.eager_tool_streaming),
            static_headers,
            initiator_header: override_rules
                .initiator_header
                .as_ref()
                .or(self.initiator_header.as_ref())
                .cloned(),
            vision_header: override_rules
                .vision_header
                .as_ref()
                .or(self.vision_header.as_ref())
                .cloned(),
            session_id_header: override_rules
                .session_id_header
                .as_ref()
                .or(self.session_id_header.as_ref())
                .cloned(),
            thread_id_header: override_rules
                .thread_id_header
                .as_ref()
                .or(self.thread_id_header.as_ref())
                .cloned(),
            model_list_format: override_rules.model_list_format.or(self.model_list_format),
        }
    }
}

/// Composable adapter behavior patch applied independently of authentication.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
pub struct AdapterDialectPatch {
    pub default_base_url: Option<String>,
    pub lock_base_url: Option<bool>,
    pub default_protocol_paths: Option<ProviderProtocolPathsConfig>,
    pub default_models_url: Option<String>,
    pub capability_family: Option<ProviderCapabilityFamilyConfig>,
    pub openai_responses_backend: Option<OpenAiResponsesBackendConfig>,
    pub openai_profile: Option<OpenAiDialectProfile>,
    pub anthropic_profile: Option<AnthropicDialectProfile>,
    pub gateway_driver: Option<GatewayDriverKind>,
    pub request_rules: DialectRequestRules,
}

impl AdapterDialectPatch {
    /// Merges `override_patch` on top of `self`, preferring set fields from
    /// `override_patch`.
    pub fn merge_over(&self, override_patch: &Self) -> Self {
        Self {
            default_base_url: override_patch
                .default_base_url
                .as_ref()
                .or(self.default_base_url.as_ref())
                .cloned(),
            lock_base_url: override_patch.lock_base_url.or(self.lock_base_url),
            default_protocol_paths: override_patch
                .default_protocol_paths
                .as_ref()
                .or(self.default_protocol_paths.as_ref())
                .cloned(),
            default_models_url: override_patch
                .default_models_url
                .as_ref()
                .or(self.default_models_url.as_ref())
                .cloned(),
            capability_family: override_patch.capability_family.or(self.capability_family),
            openai_responses_backend: override_patch
                .openai_responses_backend
                .or(self.openai_responses_backend),
            openai_profile: override_patch.openai_profile.or(self.openai_profile),
            anthropic_profile: override_patch.anthropic_profile.or(self.anthropic_profile),
            gateway_driver: override_patch.gateway_driver.or(self.gateway_driver),
            request_rules: self.request_rules.merge_over(&override_patch.request_rules),
        }
    }

    /// Returns `true` if no dialect overrides are set.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}
