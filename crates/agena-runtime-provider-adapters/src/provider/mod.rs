//! Concrete provider adapter implementations (Anthropic, OpenAI, Gemini, ...).

pub use agena_domain::{Model, ModelId, ModelSpeedMode, ModelThinkingMode};
pub use agena_runtime_provider::provider::{
    CatalogedModelsProvider, MultiAdapterProvider, parse_sap_ai_core_service_key,
};
pub use agena_runtime_provider::provider::{
    CompletionResponse, ManagedCredential, should_retry_credential,
};
pub use agena_runtime_provider::provider::{
    ModelRuntime, ProviderModelRoute, ProviderRegistry, ProviderRequestHeaderHook,
    catalog_decoration_source, with_request_cancellation, with_request_header_hook,
};

pub(crate) use agena_provider::{
    self as copilot_models, self as prompt_cache, self as protocol_ids, self as tool_stream,
};
pub use agena_runtime_provider::provider::chat_wire::ChatFunctionCallWire;
pub(crate) use agena_runtime_provider::provider::{chat_wire, core, utils, wire_message};
pub(crate) use agena_runtime_provider::provider_sse as sse;

pub mod amazon_bedrock;
pub mod anthropic;
pub(crate) mod authenticated;
pub mod gemini;
pub mod gemini_interactions;
pub mod gitlab;
mod model_pagination;
pub mod ollama;
pub mod openai;

pub use amazon_bedrock::{AmazonBedrockAdapter, AmazonBedrockAdapterOptions};
pub use anthropic::{AnthropicAdapter, AnthropicAdapterOptions};
pub use gemini::{GeminiAdapter, GeminiAdapterOptions};
pub use gemini_interactions::{GeminiInteractionsAdapter, GeminiInteractionsAdapterOptions};
pub use gitlab::GitlabProvider;
pub use gitlab::{
    default_ai_gateway_headers as default_gitlab_ai_gateway_headers,
    default_feature_flags as default_gitlab_feature_flags,
};
pub use ollama::OllamaAdapter;
pub use openai::{
    OpenAiChatCompletionsAdapter, OpenAiChatCompletionsAdapterOptions, OpenAiResponsesAdapter,
    OpenAiResponsesAdapterOptions,
};

/// Formats a mid-conversation `Role::System` turn as an inline `<system-reminder>`
/// user text block, avoiding double-wrapping if already enclosed in `<system-reminder>`.
pub(crate) fn format_inline_system_reminder(text: &str) -> Option<String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return None;
    }
    if trimmed.starts_with("<system-reminder>") && trimmed.ends_with("</system-reminder>") {
        Some(trimmed.to_owned())
    } else {
        Some(format!("<system-reminder>\n{text}\n</system-reminder>"))
    }
}

#[cfg(test)]
mod inline_system_reminder_tests {
    use super::format_inline_system_reminder;

    #[test]
    fn wraps_plain_text_and_avoids_double_wrapping() {
        assert_eq!(format_inline_system_reminder("   "), None);
        assert_eq!(
            format_inline_system_reminder("Policy update").as_deref(),
            Some("<system-reminder>\nPolicy update\n</system-reminder>")
        );
        assert_eq!(
            format_inline_system_reminder("<system-reminder>\nAlready wrapped\n</system-reminder>")
                .as_deref(),
            Some("<system-reminder>\nAlready wrapped\n</system-reminder>")
        );
    }
}
