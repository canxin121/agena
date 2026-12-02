use agena_domain::Role;
use agena_domain::*;
use agena_provider::{
    AnthropicProfile, CompletionFinishReason, CompletionToolCall, CompletionUsage,
    ProviderClientIdentityProfile,
};
use async_trait::async_trait;
use futures_core::Stream;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};
use tokio::sync::Mutex;

use crate::{
    ProviderError,
    provider::{
        CompletionResponse, ManagedCredential, ModelRuntime, prompt_cache, sse, utils, wire_message,
    },
};
use agena_provider::CompletionStreamEvent;
use agena_provider::{AuthData, CompletionRequest};
use agena_runtime_contracts::part::{AttachmentItem, AttachmentKind};

const PROVIDER_ID: &str = "anthropic";
const ANTHROPIC_VERSION: &str = "2023-06-01";
const FIRST_PARTY_ANTHROPIC_HOSTS: &[&str] = &["api.anthropic.com", "api-staging.anthropic.com"];
const DEFAULT_ANTHROPIC_FEATURE_BETA_HEADER: &str =
    "interleaved-thinking-2025-05-14,thinking-token-count-2026-05-13,effort-2025-11-24";
const CLAUDE_CODE_BETA_TOKEN: &str = "claude-code-20250219";
const DEFAULT_COPILOT_BASE_URL: &str = "https://api.githubcopilot.com";
const DEFAULT_COPILOT_ANTHROPIC_BETA_HEADER: &str = "interleaved-thinking-2025-05-14";
const ADAPTER_KIND: &str = "anthropic";

#[derive(Clone)]
/// Adapter for Anthropic.
pub struct AnthropicAdapter {
    client_identity: crate::ProviderClientIdentity,
    client_identity_profile: ProviderClientIdentityProfile,
    id: String,
    client: reqwest::Client,
    api_key: ManagedCredential,
    base_url: String,
    default_model: ModelId,
    auth_data: Option<Arc<Mutex<AuthData>>>,
    auth_header: String,
    auth_scheme: Option<String>,
    models_url: Option<String>,
    messages_url: Option<String>,
    profile: AnthropicProfile,
    extra_headers: HashMap<String, String>,
    eager_input_streaming_override: Option<bool>,
}

#[derive(Clone)]
/// Options for the Anthropic adapter.
pub struct AnthropicAdapterOptions {
    pub client_identity: crate::ProviderClientIdentity,
    pub client_identity_profile: ProviderClientIdentityProfile,
    pub auth_data: Option<Arc<Mutex<AuthData>>>,
    pub auth_header: String,
    pub auth_scheme: Option<String>,
    pub models_url: Option<String>,
    pub messages_url: Option<String>,
    pub profile: AnthropicProfile,
    pub extra_beta_header: Option<String>,
    pub override_beta_header: bool,
    pub extra_headers: HashMap<String, String>,
    pub eager_input_streaming_override: Option<bool>,
}

impl Default for AnthropicAdapterOptions {
    fn default() -> Self {
        Self {
            client_identity: Default::default(),
            client_identity_profile: ProviderClientIdentityProfile::Agena,
            auth_data: None,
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

mod anthropic_requests;
mod anthropic_runtime;
mod anthropic_setup;
mod anthropic_transport;
pub(crate) use self::anthropic_runtime::normalize_domain;
pub(crate) use agena_provider::{
    AnthropicBinarySource, AnthropicMessage, AnthropicMessagesRequest, AnthropicMessagesResponse,
    AnthropicModelListResponse, AnthropicSseEvent, AnthropicTextBlock, AnthropicThinkingBlockState,
    AnthropicToolCallState, AnthropicUsage, anthropic_model_rejects_sampling,
    anthropic_thinking_metadata, anthropic_thinking_parts, anthropic_wire_tool_name,
    json_value_to_string, map_anthropic_usage, merge_anthropic_usage,
};

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn anthropic_feature_betas_are_independent_of_claude_code_identity() {
        let request = serde_json::from_value(json!({
            "model": "claude-opus-4-6",
            "messages": [],
            "responses_api_metadata": {
                "installation_id": "installation",
                "session_id": "session",
                "thread_id": "thread",
                "turn_id": "turn",
                "window_id": "window"
            }
        }))
        .unwrap();
        let build = |base, profile, client_identity_profile| {
            AnthropicAdapter::new_managed_with_options(
                "anthropic",
                reqwest::Client::new(),
                ManagedCredential::static_value("test key", "key"),
                base,
                "claude-opus-4-6",
                AnthropicAdapterOptions {
                    profile,
                    client_identity_profile,
                    ..Default::default()
                },
            )
        };
        let features =
            "interleaved-thinking-2025-05-14,thinking-token-count-2026-05-13,effort-2025-11-24";
        let standard = build(
            "https://api.anthropic.com/v1",
            AnthropicProfile::Standard,
            ProviderClientIdentityProfile::Agena,
        );
        let headers = standard.auth_headers("key", Some(&request));
        assert_eq!(headers["user-agent"], AGENA_USER_AGENT);
        assert_eq!(headers["anthropic-beta"], features);
        assert!(!headers.contains_key("x-app"));
        assert!(!headers.contains_key("X-Claude-Code-Session-Id"));

        let claude_code = build(
            "https://api.anthropic.com/v1",
            AnthropicProfile::Standard,
            ProviderClientIdentityProfile::ClaudeCode,
        );
        let headers = claude_code.auth_headers("key", Some(&request));
        assert_eq!(
            headers["user-agent"],
            claude_code.client_identity.claude_code_api_user_agent()
        );
        assert_eq!(
            headers["anthropic-beta"],
            format!("claude-code-20250219,{features}")
        );
        assert_eq!(headers["x-app"], "cli");
        assert_eq!(headers["X-Claude-Code-Session-Id"], "session");

        let copilot = build(
            "https://api.githubcopilot.com",
            AnthropicProfile::GithubCopilot,
            ProviderClientIdentityProfile::Agena,
        );
        let headers = copilot.auth_headers("key", Some(&request));
        assert_eq!(headers["user-agent"], AGENA_USER_AGENT);
        assert_eq!(headers["anthropic-beta"], "interleaved-thinking-2025-05-14");
        assert!(!headers.contains_key("x-app"));
        assert!(!headers.contains_key("X-Claude-Code-Session-Id"));
    }
}
