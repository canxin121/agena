use agena_domain::*;
use agena_domain::{ModelCapabilities, Role};
pub(super) use agena_domain::{ModelMetadata, ModelTokenLimits};
use agena_provider::{
    AuthData, CapabilityFamily, CompletionFinishReason, CompletionStreamEvent, CompletionToolCall,
    CompletionUsage, OpenAiProfile, OpenAiResponsesBackend, ProviderImageCapabilities,
    ProviderImageOperation, ProviderImageRequest, ProviderImageResponse,
    ProviderNativeToolArtifact, ProviderNativeToolKind, ResponsesApiRequestMetadata,
};
use async_trait::async_trait;
use futures_core::Stream;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    sync::Arc,
};
use tokio::sync::Mutex;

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
mod openai_wire;

use self::openai_models::*;
use self::openai_provider_native_tools::*;
use self::openai_response_types::*;
use self::openai_wire::*;
use agena_provider::ProviderClientIdentityProfile;

// Re-export the tool-stream helpers so sibling adapters (e.g. amazon-bedrock's
// chat-compat path) can route tool deltas through the shared accumulator.
pub(crate) use self::openai_wire::{
    chat_tool_stream_input, completion_event_from_tool_stream_update,
};

const CHATGPT_CODEX_ORIGINATOR: &str = crate::RUNTIME_CODEX_ORIGINATOR;
const DEFAULT_COPILOT_BASE_URL: &str = "https://api.githubcopilot.com";
const RESPONSES_ADAPTER_KIND: &str = "openai_responses";
const CHAT_COMPLETIONS_ADAPTER_KIND: &str = "openai_chat_completions";

#[derive(Clone)]
#[doc(hidden)]
/// Transport for OpenAI-compatible providers.
pub struct OpenAiTransport {
    client_identity: crate::ProviderClientIdentity,
    client_identity_profile: ProviderClientIdentityProfile,
    id: String,
    client: reqwest::Client,
    api_key: ManagedCredential,
    base_url: String,
    default_model: ModelId,
    backend: OpenAiResponsesBackend,
    auth_data: Option<Arc<Mutex<AuthData>>>,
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
    client_identity: crate::ProviderClientIdentity,
    client_identity_profile: ProviderClientIdentityProfile,
    backend: OpenAiResponsesBackend,
    auth_data: Option<Arc<Mutex<AuthData>>>,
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
    pub client_identity: crate::ProviderClientIdentity,
    pub client_identity_profile: ProviderClientIdentityProfile,
    pub backend: OpenAiResponsesBackend,
    pub auth_data: Option<Arc<Mutex<AuthData>>>,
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
            client_identity: Default::default(),
            client_identity_profile: ProviderClientIdentityProfile::Agena,
            backend: OpenAiResponsesBackend::Api,
            auth_data: None,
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
    pub client_identity: crate::ProviderClientIdentity,
    pub client_identity_profile: ProviderClientIdentityProfile,
    pub auth_data: Option<Arc<Mutex<AuthData>>>,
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
            client_identity: Default::default(),
            client_identity_profile: ProviderClientIdentityProfile::Agena,
            auth_data: None,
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

fn openai_reasoning_items_from_output(
    items: Option<&[OpenAiOutputItem]>,
) -> Vec<serde_json::Value> {
    items
        .into_iter()
        .flatten()
        .filter_map(|item| {
            if item.kind.as_deref() != Some("reasoning") {
                return None;
            }
            let encrypted_content = item
                .encrypted_content
                .as_deref()
                .filter(|content| !content.trim().is_empty())
                .map(ToOwned::to_owned);
            let summary = item
                .summary
                .iter()
                .flatten()
                .filter_map(|part| part.text.as_deref())
                .filter(|text| !text.trim().is_empty())
                .map(|text| {
                    serde_json::json!({
                        "type": "summary_text",
                        "text": text,
                    })
                })
                .collect::<Vec<_>>();
            let mut content = item
                .content
                .iter()
                .flatten()
                .filter_map(|part| {
                    part.text
                        .as_deref()
                        .filter(|text| !text.trim().is_empty())
                        .map(|text| {
                            serde_json::json!({
                                "type": part.kind.as_deref().unwrap_or("reasoning_text"),
                                "text": text,
                            })
                        })
                })
                .collect::<Vec<_>>();
            // A `reasoning_content` model (e.g. deepseek) returns reasoning as
            // a `summary` (or streaming deltas) without a `content` array or
            // `encrypted_content`. Fall back to the summary text so the item
            // survives into the replay carrier and can be passed back.
            if content.is_empty() && !summary.is_empty() {
                content = summary
                    .iter()
                    .filter_map(|item| item.get("text").and_then(serde_json::Value::as_str))
                    .map(|text| {
                        serde_json::json!({
                            "type": "reasoning_text",
                            "text": text,
                        })
                    })
                    .collect();
            }
            // Preserve a reasoning item when it carries either encrypted
            // content (OpenAI-style) or plain text content (chat-style
            // `reasoning_content` models that must replay their reasoning).
            if encrypted_content.is_none() && content.is_empty() {
                return None;
            }
            let mut normalized = serde_json::json!({
                "type": "reasoning",
                "summary": summary,
            });
            if let Some(encrypted_content) = encrypted_content {
                normalized["encrypted_content"] = serde_json::Value::String(encrypted_content);
            }
            if !content.is_empty() {
                normalized["content"] = serde_json::Value::Array(content);
            }
            Some(normalized)
        })
        .collect()
}

fn openai_reasoning_item_from_event(
    event: &serde_json::Value,
) -> Option<(String, serde_json::Value)> {
    let event_type = event.get("type").and_then(serde_json::Value::as_str)?;
    if !matches!(
        event_type,
        "response.output_item.added" | "response.output_item.done"
    ) {
        return None;
    }
    let item = event.get("item")?;
    if item.get("type").and_then(serde_json::Value::as_str) != Some("reasoning") {
        return None;
    }
    let encrypted_content = item
        .get("encrypted_content")
        .and_then(serde_json::Value::as_str)
        .filter(|content| !content.trim().is_empty())
        .map(ToOwned::to_owned);
    let summary: Vec<serde_json::Value> = item
        .get("summary")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|item| {
                    item.get("text")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|text| !text.trim().is_empty())
                })
                .cloned()
                .collect()
        })
        .unwrap_or_default();
    let mut content = item
        .get("content")
        .and_then(serde_json::Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter(|item| {
                    item.get("text")
                        .and_then(serde_json::Value::as_str)
                        .is_some_and(|text| !text.trim().is_empty())
                })
                .cloned()
                .collect::<Vec<_>>()
        })
        .filter(|content| !content.is_empty());
    // Fall back to the summary text (chat-style `reasoning_content` models)
    // when no explicit content array is present, so the reasoning survives
    // into the replay carrier.
    if content.as_ref().is_none_or(|content| content.is_empty()) {
        let summary_text = summary
            .iter()
            .filter_map(|item| item.get("text").and_then(serde_json::Value::as_str))
            .map(|text| {
                serde_json::json!({
                    "type": "reasoning_text",
                    "text": text,
                })
            })
            .collect::<Vec<_>>();
        if !summary_text.is_empty() {
            content = Some(summary_text);
        }
    }
    // Preserve a reasoning item when it carries either encrypted content or
    // plain text content (chat-style `reasoning_content` models that must
    // replay their reasoning back to the API).
    if encrypted_content.is_none() && content.as_ref().is_none_or(|content| content.is_empty()) {
        return None;
    }
    let mut normalized = serde_json::json!({
        "type": "reasoning",
        "summary": summary,
    });
    if let Some(encrypted_content) = encrypted_content {
        normalized["encrypted_content"] = serde_json::Value::String(encrypted_content);
    }
    if let Some(content) = content {
        normalized["content"] = serde_json::Value::Array(content);
    }
    // The output index is stable across `added` -> `done` even when the
    // provider item id appears only on the later event. Prefer it whenever it
    // exists so one reasoning item cannot split into two replay slots when its
    // transport id arrives late.
    let key = event
        .get("output_index")
        .and_then(serde_json::Value::as_u64)
        .map(|index| format!("output-index:{index}"))
        .or_else(|| {
            item.get("id")
                .and_then(serde_json::Value::as_str)
                .map(str::trim)
                .filter(|id| !id.is_empty())
                .map(ToOwned::to_owned)
        })
        .unwrap_or_else(|| utils::request_shape_fingerprint(&normalized));
    Some((key, normalized))
}

fn merge_openai_reasoning_item(current: &mut serde_json::Value, update: serde_json::Value) {
    if let Some(merged) = utils::merge_provider_metadata(Some(current.clone()), Some(update)) {
        *current = merged;
    }
}

/// Track the lifecycle of Responses output items so a damaged terminal frame
/// (or a stream that ends without one) can be told apart from a genuinely
/// truncated answer. Only a stream whose every opened item was closed may be
/// recovered as a successful turn: at that point the provider has delivered
/// the complete visible answer and merely lost its terminator.
#[derive(Default)]
struct ResponsesItemProgress {
    /// `output_index` of every item that is currently open.
    open: BTreeSet<u64>,
    /// Items that were closed without ever being opened first.
    completed: usize,
    /// Whether any output item was observed at all.
    seen: bool,
}

impl ResponsesItemProgress {
    fn observe(&mut self, event: &serde_json::Value) {
        let Some(event_type) = event.get("type").and_then(serde_json::Value::as_str) else {
            return;
        };
        let output_index = event
            .get("output_index")
            .and_then(serde_json::Value::as_u64);
        match (event_type, output_index) {
            ("response.output_item.added", Some(index)) => {
                self.seen = true;
                self.open.insert(index);
            }
            ("response.output_item.done", Some(index)) => {
                self.seen = true;
                if !self.open.remove(&index) {
                    self.completed += 1;
                }
            }
            _ => {}
        }
    }

    /// Every item the provider opened has been closed, so the visible answer
    /// is complete even though no terminal event arrived.
    fn all_items_complete(&self) -> bool {
        self.seen && self.open.is_empty()
    }

    /// Recover a `Completed` event for a damaged terminal path, or `None` when
    /// the stream must stay an error.
    fn recovered_finish_reason(
        &self,
        provider_id: &str,
        error: &ProviderError,
        finish_reason: Option<&str>,
        saw_tool_call: bool,
    ) -> Option<CompletionFinishReason> {
        if !self.all_items_complete() {
            return None;
        }
        tracing::warn!(
            provider_id,
            adapter = RESPONSES_ADAPTER_KIND,
            operation = "complete_stream.responses",
            output_items = self.completed,
            error = %error,
            "responses stream ended without a usable terminal event after every output item completed; closing the turn with the delivered content"
        );
        CompletionFinishReason::normalize_with_tool_calls(
            CompletionFinishReason::from_provider(finish_reason),
            saw_tool_call,
        )
        .or(Some(CompletionFinishReason::Stop))
    }
}

/// Preserve reasoning that arrived only as deltas (chat-style
/// `reasoning_content` models) as a synthetic reasoning item so the model
/// receives its prior reasoning back on the next request.
fn ensure_streaming_reasoning_item(
    reasoning_items: &mut Vec<(String, serde_json::Value)>,
    streaming_reasoning_text: &str,
) {
    if streaming_reasoning_text.trim().is_empty()
        || reasoning_items.iter().any(|(_, item)| {
            item.get("content")
                .and_then(serde_json::Value::as_array)
                .is_some_and(|content| !content.is_empty())
        })
    {
        return;
    }
    reasoning_items.push((
        "streaming_reasoning".to_owned(),
        serde_json::json!({
            "type": "reasoning",
            "summary": [],
            "content": [{
                "type": "reasoning_text",
                "text": streaming_reasoning_text,
            }],
        }),
    ));
}

fn openai_responses_metadata(
    response_id: Option<String>,
    reasoning_items: impl IntoIterator<Item = serde_json::Value>,
) -> Option<serde_json::Value> {
    let items = reasoning_items.into_iter().collect::<Vec<_>>();
    let mut metadata = serde_json::Map::new();
    if let Some(response_id) = utils::normalize_optional_text(response_id) {
        metadata.insert(
            "response_id".to_owned(),
            serde_json::Value::String(response_id),
        );
    }
    if !items.is_empty() {
        metadata.insert(
            "openai_reasoning_items".to_owned(),
            serde_json::Value::Array(items),
        );
    }
    (!metadata.is_empty()).then_some(serde_json::Value::Object(metadata))
}

#[derive(Clone, Copy, Default)]
struct RequestHeaderContext<'a> {
    responses_api_metadata: Option<&'a ResponsesApiRequestMetadata>,
    prompt_cache_key: Option<&'a str>,
    session_affinity: Option<&'a str>,
    prompt_window_generation: Option<u64>,
    initiator: Option<&'a str>,
    vision_request: bool,
    request_headers: Option<&'a std::collections::BTreeMap<String, String>>,
}

impl<'a> RequestHeaderContext<'a> {
    fn from_request(request: &'a CompletionRequest) -> Self {
        Self {
            responses_api_metadata: request.responses_api_metadata.as_ref(),
            prompt_cache_key: request.prompt_cache_key.as_deref(),
            session_affinity: None,
            prompt_window_generation: request.prompt_window_generation,
            initiator: Some(OpenAiTransport::initiator(request)),
            vision_request: OpenAiTransport::is_vision_request(request),
            request_headers: Some(&request.request_override.headers),
        }
    }

    fn from_chat_request(
        request: &'a CompletionRequest,
        session_affinity: Option<&'a str>,
    ) -> Self {
        Self {
            session_affinity,
            ..Self::from_request(request)
        }
    }

    fn none() -> Self {
        Self::default()
    }

    fn window_id_header(&self) -> Option<String> {
        self.responses_api_metadata
            .map(|metadata| metadata.window_id.clone())
            .or_else(|| {
                self.prompt_cache_key.map(|prompt_cache_key| {
                    format!(
                        "{}:{}",
                        prompt_cache_key,
                        self.prompt_window_generation.unwrap_or_default()
                    )
                })
            })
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
mod client_identity_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn encrypted_reasoning_and_codex_identity_are_independent() {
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
        let fallback_context = RequestHeaderContext {
            prompt_cache_key: Some("cache"),
            prompt_window_generation: Some(2),
            ..Default::default()
        };
        let auth_data = Arc::new(Mutex::new(
            serde_json::from_value(json!({
                "type": "oauth",
                "refresh": "fixture-refresh",
                "access": "fixture-access",
                "expires_at_ms": 0,
                "account_id": "test-account",
                "chatgpt_account_is_fedramp": true
            }))
            .unwrap(),
        ));

        for (base, backend, profile, identity, supports_encrypted, uses_codex) in [
            (
                "https://api.openai.com/v1",
                OpenAiResponsesBackend::Api,
                OpenAiProfile::Standard,
                ProviderClientIdentityProfile::Agena,
                true,
                false,
            ),
            (
                "https://compatible.example.test/v1",
                OpenAiResponsesBackend::Api,
                OpenAiProfile::Standard,
                ProviderClientIdentityProfile::Codex,
                false,
                true,
            ),
            (
                "https://chatgpt.com/backend-api/codex",
                OpenAiResponsesBackend::ChatgptCodex,
                OpenAiProfile::Standard,
                ProviderClientIdentityProfile::Agena,
                true,
                true,
            ),
            (
                "https://api.githubcopilot.com",
                OpenAiResponsesBackend::Api,
                OpenAiProfile::GithubCopilot,
                ProviderClientIdentityProfile::Agena,
                false,
                false,
            ),
        ] {
            let adapter = OpenAiResponsesAdapter::new_managed_with_options(
                "openai",
                reqwest::Client::new(),
                ManagedCredential::static_value("test key", "key"),
                base,
                "gpt-5",
                OpenAiResponsesAdapterOptions {
                    backend,
                    profile,
                    auth_data: Some(auth_data.clone()),
                    capability_family: CapabilityFamily::OpenAiCompatible,
                    client_identity_profile: identity,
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
            let fallback_headers = adapter.resolved_headers(fallback_context);
            if uses_codex {
                assert_eq!(
                    headers["user-agent"],
                    adapter.client_identity.codex_user_agent()
                );
                assert_eq!(headers["originator"], CHATGPT_CODEX_ORIGINATOR);
                assert_eq!(headers["session-id"], "session");
                assert_eq!(headers["x-codex-window-id"], "window");
                assert_eq!(headers["x-codex-parent-thread-id"], "parent");
                assert_eq!(fallback_headers["x-codex-window-id"], "cache:2");
                assert_eq!(
                    adapter.responses_client_metadata(context),
                    Some(metadata.client_metadata())
                );
            } else {
                assert_eq!(headers["user-agent"], agena_domain::AGENA_USER_AGENT);
                for name in [
                    "originator",
                    "session-id",
                    "x-codex-window-id",
                    "x-codex-turn-metadata",
                ] {
                    assert!(!headers.contains_key(name), "{base} sent {name}");
                }
                assert!(!fallback_headers.contains_key("x-codex-window-id"));
                assert_eq!(adapter.responses_client_metadata(context), None);
            }
            let models_url = adapter.list_models_endpoint().unwrap();
            if backend == OpenAiResponsesBackend::ChatgptCodex {
                assert_eq!(headers["ChatGPT-Account-ID"], "test-account");
                assert_eq!(headers["X-OpenAI-Fedramp"], "true");
                assert_eq!(
                    models_url,
                    format!(
                        "{base}/models?client_version={}",
                        adapter.client_identity.codex_package_version()
                    )
                );
            } else {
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

#[cfg(test)]
mod responses_item_progress_tests {
    use super::*;

    fn progress(events: &[serde_json::Value]) -> ResponsesItemProgress {
        let mut progress = ResponsesItemProgress::default();
        for event in events {
            progress.observe(event);
        }
        progress
    }

    fn item(event: &str, index: u64) -> serde_json::Value {
        serde_json::json!({"type": event, "output_index": index})
    }

    fn truncation_error() -> ProviderError {
        ProviderError::Provider("stream closed before a terminal response event".to_owned())
    }

    #[test]
    fn a_damaged_terminal_frame_after_every_item_completed_recovers_the_turn() {
        // The failing production trace: reasoning and message items both
        // closed, then the gateway's `response.completed` frame was corrupt.
        let progress = progress(&[
            item("response.output_item.added", 0),
            item("response.output_item.done", 0),
            item("response.output_item.added", 1),
            item("response.output_item.done", 1),
        ]);
        let finish = progress
            .recovered_finish_reason("local", &truncation_error(), Some("stop"), false)
            .expect("a delivered answer must not be discarded by its terminator");
        assert_eq!(finish, CompletionFinishReason::Stop);
    }

    #[test]
    fn an_item_still_open_keeps_the_stream_truncated() {
        let progress = progress(&[
            item("response.output_item.added", 0),
            item("response.output_item.done", 0),
            item("response.output_item.added", 1),
        ]);
        assert!(!progress.all_items_complete());
        assert!(
            progress
                .recovered_finish_reason("local", &truncation_error(), Some("stop"), false)
                .is_none(),
            "an unterminated output item is a real truncation"
        );
    }

    #[test]
    fn a_stream_without_output_items_is_never_recovered() {
        let progress = progress(&[serde_json::json!({"type": "response.created"})]);
        assert!(
            progress
                .recovered_finish_reason("local", &truncation_error(), None, false)
                .is_none(),
            "nothing was delivered, so the failure must surface"
        );
    }

    #[test]
    fn tool_call_items_recover_as_tool_calls() {
        let progress = progress(&[
            item("response.output_item.added", 0),
            item("response.output_item.done", 0),
        ]);
        let finish = progress
            .recovered_finish_reason("local", &truncation_error(), Some("tool_calls"), true)
            .expect("a completed tool call must still run");
        assert_eq!(finish, CompletionFinishReason::ToolCalls);
    }

    #[test]
    fn streaming_reasoning_is_preserved_only_when_no_item_carried_it() {
        let mut items = Vec::new();
        ensure_streaming_reasoning_item(&mut items, "  ");
        assert!(items.is_empty(), "blank reasoning adds no replay item");

        ensure_streaming_reasoning_item(&mut items, "considered the sources");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].0, "streaming_reasoning");

        // A second call must not duplicate the synthetic item.
        ensure_streaming_reasoning_item(&mut items, "considered the sources");
        assert_eq!(items.len(), 1);
    }
}
