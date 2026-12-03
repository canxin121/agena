use agena_domain::*;
use agena_domain::{ModelCapabilities, Role};
pub(super) use agena_domain::{ModelMetadata, ModelTokenLimits};
use agena_provider::{
    CapabilityFamily, CompletionFinishReason, CompletionStreamEvent, DialectRequestRules,
    OpenAiProfile, OpenAiResponsesBackend, ProviderImageCapabilities, ProviderImageOperation,
    ProviderImageRequest, ProviderImageResponse, ProviderNativeToolKind,
    ResponsesApiRequestMetadata,
};
use async_trait::async_trait;
use futures_core::Stream;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

use super::copilot_models::CopilotModelExtension;
use super::protocol_ids;
use super::tool_stream::{
    ToolStreamAccumulator, ToolStreamInput, ToolStreamInputKind, ToolStreamUpdate,
};

use crate::{
    ProviderError,
    provider::{
        CompletionResponse, ManagedCredential, ModelRuntime,
        chat_wire::{self, ChatCompletionRequest, ChatCompletionResponse, ChatStreamOptions},
        prompt_cache, sse, utils, wire_message,
    },
};
use agena_domain::{CapabilitySupport, ModelInputModality, StructuredObject};
use agena_provider::CompletionRequest;
use agena_runtime_contracts::part::{AttachmentItem, AttachmentKind, AttachmentSource};

mod openai_models;
mod openai_provider_native_tools;
mod openai_requests;
mod openai_response_builders;
mod openai_response_types;
mod openai_runtime;
mod openai_setup;
mod openai_stream;
mod openai_wire;

pub use self::openai_models::OpenAiCodexCatalogMetadata;
use self::openai_models::*;
use self::openai_provider_native_tools::*;
use self::openai_response_types::*;
use self::openai_wire::*;

// Re-export the tool-stream helpers so sibling adapters (e.g. amazon-bedrock's
// chat-compat path) can route tool deltas through the shared accumulator.
pub(crate) use self::openai_wire::{
    chat_tool_stream_input, completion_event_from_tool_stream_update,
};

const CHATGPT_CODEX_MODELS_CLIENT_VERSION: &str = "99.0.0";
const RESPONSES_ADAPTER_KIND: &str = "openai_responses";
const CHAT_COMPLETIONS_ADAPTER_KIND: &str = "openai_chat_completions";

#[derive(Clone)]
#[doc(hidden)]
/// Transport for OpenAI-compatible providers.
pub struct OpenAiTransport {
    id: String,
    client: reqwest::Client,
    api_key: ManagedCredential,
    base_url: String,
    default_model: ModelId,
    backend: OpenAiResponsesBackend,
    protocol_path: String,
    rules: DialectRequestRules,
    profile: OpenAiProfile,
    models_url: Option<String>,
    auth_header: String,
    auth_scheme: Option<String>,
    capability_family: CapabilityFamily,
    extra_headers: HashMap<String, String>,
    top_level_prompt_cache_override: Option<bool>,
}

#[derive(Clone)]
/// Adapter for the OpenAI Responses API.
pub struct OpenAiResponsesAdapter {
    transport: OpenAiTransport,
}

#[derive(Clone)]
/// Adapter for the OpenAI Chat Completions API.
pub struct OpenAiChatCompletionsAdapter {
    transport: OpenAiTransport,
}

#[derive(Clone)]
struct OpenAiTransportOptions {
    backend: OpenAiResponsesBackend,
    protocol_path: String,
    rules: DialectRequestRules,
    profile: OpenAiProfile,
    models_url: Option<String>,
    auth_header: String,
    auth_scheme: Option<String>,
    capability_family: CapabilityFamily,
    extra_headers: HashMap<String, String>,
    top_level_prompt_cache_override: Option<bool>,
}

#[derive(Clone)]
/// Options of the OpenAI Responses adapter.
pub struct OpenAiResponsesAdapterOptions {
    pub backend: OpenAiResponsesBackend,
    pub protocol_path: String,
    pub rules: DialectRequestRules,
    pub profile: OpenAiProfile,
    pub models_url: Option<String>,
    pub auth_header: String,
    pub auth_scheme: Option<String>,
    pub capability_family: CapabilityFamily,
    pub extra_headers: HashMap<String, String>,
    pub top_level_prompt_cache_override: Option<bool>,
}

impl Default for OpenAiResponsesAdapterOptions {
    fn default() -> Self {
        Self {
            backend: OpenAiResponsesBackend::Api,
            protocol_path: String::new(),
            rules: DialectRequestRules::default(),
            profile: OpenAiProfile::Standard,
            models_url: None,
            auth_header: "authorization".to_owned(),
            auth_scheme: Some("Bearer".to_owned()),
            capability_family: CapabilityFamily::OpenAi,
            extra_headers: HashMap::new(),
            top_level_prompt_cache_override: None,
        }
    }
}

#[derive(Clone)]
/// Options of the OpenAI Chat Completions adapter.
pub struct OpenAiChatCompletionsAdapterOptions {
    pub protocol_path: String,
    pub rules: DialectRequestRules,
    pub profile: OpenAiProfile,
    pub models_url: Option<String>,
    pub auth_header: String,
    pub auth_scheme: Option<String>,
    pub capability_family: CapabilityFamily,
    pub extra_headers: HashMap<String, String>,
    pub top_level_prompt_cache_override: Option<bool>,
}

impl Default for OpenAiChatCompletionsAdapterOptions {
    fn default() -> Self {
        Self {
            protocol_path: String::new(),
            rules: DialectRequestRules::default(),
            profile: OpenAiProfile::Standard,
            models_url: None,
            auth_header: "authorization".to_owned(),
            auth_scheme: Some("Bearer".to_owned()),
            capability_family: CapabilityFamily::OpenAi,
            extra_headers: HashMap::new(),
            top_level_prompt_cache_override: None,
        }
    }
}

impl std::ops::Deref for OpenAiResponsesAdapter {
    type Target = OpenAiTransport;

    fn deref(&self) -> &Self::Target {
        &self.transport
    }
}

impl std::ops::Deref for OpenAiChatCompletionsAdapter {
    type Target = OpenAiTransport;

    fn deref(&self) -> &Self::Target {
        &self.transport
    }
}

#[derive(Debug)]
struct OpenAiResponsesToolPlan {
    tools: Vec<serde_json::Value>,
    include: Vec<String>,
}

#[derive(Clone, Copy, Default)]
struct RequestHeaderContext<'a> {
    responses_api_metadata: Option<&'a ResponsesApiRequestMetadata>,
    session_affinity: Option<&'a str>,
    cache_key: Option<&'a str>,
    initiator: Option<&'a str>,
    vision_request: bool,
    request_headers: Option<&'a std::collections::BTreeMap<String, String>>,
}

impl<'a> RequestHeaderContext<'a> {
    fn from_request(request: &'a CompletionRequest, _profile: OpenAiProfile) -> Self {
        Self {
            responses_api_metadata: request.responses_api_metadata.as_ref(),
            session_affinity: None,
            cache_key: request.prompt_cache_key.as_deref(),
            initiator: Some(OpenAiTransport::initiator(request)),
            vision_request: OpenAiTransport::is_vision_request(request),
            request_headers: Some(&request.request_override.headers),
        }
    }

    fn from_chat_request(
        request: &'a CompletionRequest,
        session_affinity: Option<&'a str>,
        profile: OpenAiProfile,
    ) -> Self {
        Self {
            session_affinity,
            ..Self::from_request(request, profile)
        }
    }

    fn none() -> Self {
        Self::default()
    }

    fn session_affinity_header(&self) -> Option<&str> {
        self.session_affinity
            .filter(|value| !value.trim().is_empty())
    }

    fn initiator_header(&self) -> &str {
        self.initiator.unwrap_or("agent")
    }
}

#[cfg(test)]
mod header_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn chatgpt_uses_agena_identity_and_keeps_account_and_session_routing() {
        let metadata = serde_json::from_value(json!({
            "installation_id": "installation",
            "session_id": "session",
            "thread_id": "thread",
            "turn_id": "turn",
            "window_id": "window",
            "parent_thread_id": "parent"
        }))
        .unwrap();
        let context = RequestHeaderContext {
            responses_api_metadata: Some(&metadata),
            ..Default::default()
        };
        for (base, backend, profile, supports_encrypted) in [
            (
                "https://api.openai.com/v1",
                OpenAiResponsesBackend::Api,
                OpenAiProfile::Standard,
                true,
            ),
            (
                "https://compatible.example.test/v1",
                OpenAiResponsesBackend::Api,
                OpenAiProfile::Standard,
                false,
            ),
            (
                "https://chatgpt.com/backend-api/codex",
                OpenAiResponsesBackend::ChatgptCodex,
                OpenAiProfile::Standard,
                true,
            ),
            (
                "https://api.githubcopilot.com",
                OpenAiResponsesBackend::Api,
                OpenAiProfile::GithubCopilot,
                false,
            ),
        ] {
            let adapter = OpenAiResponsesAdapter::new_managed_with_options(
                "openai",
                reqwest::Client::new(),
                crate::test_support::api_key("key"),
                base,
                "gpt-5",
                OpenAiResponsesAdapterOptions {
                    backend,
                    profile,
                    capability_family: CapabilityFamily::OpenAiCompatible,
                    ..Default::default()
                },
            );
            assert_eq!(
                OpenAiTransport::responses_include(
                    vec![],
                    None,
                    adapter.supports_encrypted_reasoning_include()
                ),
                supports_encrypted.then(|| vec!["reasoning.encrypted_content".to_owned()]),
                "{base}",
            );
            let headers = adapter.resolved_headers(context);
            assert_eq!(headers["user-agent"], AGENA_USER_AGENT);
            for name in [
                "x-codex-window-id",
                "x-codex-turn-metadata",
                "x-codex-parent-thread-id",
                "x-openai-subagent",
            ] {
                assert!(!headers.contains_key(name), "{base} sent {name}");
            }
            let models_url = adapter
                .endpoint(openai_setup::OpenAiEndpoint::Models(None), None)
                .unwrap();
            if backend == OpenAiResponsesBackend::ChatgptCodex {
                assert_eq!(headers["originator"], AGENA_CLIENT_NAME);
                assert_eq!(headers["session-id"], "session");
                assert_eq!(headers["thread-id"], "thread");
                assert_eq!(models_url, format!("{base}/models?client_version=99.0.0"));
            } else {
                assert!(!headers.contains_key("originator"));
                assert!(!headers.contains_key("session-id"));
                assert!(!headers.contains_key("thread-id"));
                assert!(!headers.contains_key("ChatGPT-Account-ID"));
                assert!(!headers.contains_key("X-OpenAI-Fedramp"));
                assert_eq!(models_url, format!("{base}/models"));
            }
            if profile == OpenAiProfile::GithubCopilot {
                assert_eq!(headers["Openai-Intent"], "conversation-edits");
            }
        }
    }
}
