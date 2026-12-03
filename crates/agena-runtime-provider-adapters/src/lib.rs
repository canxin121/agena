//! Vendor-specific provider implementations.

pub use agena_runtime_provider::ProviderError;

pub mod auth_methods;
pub mod config_support;

pub use auth_methods::register_builtin_auth_methods;
pub mod provider;

pub use provider::{
    AmazonBedrockAdapter, AmazonBedrockAdapterOptions, AnthropicAdapter, AnthropicAdapterOptions,
    GeminiAdapter, GeminiAdapterOptions, GeminiInteractionsAdapter,
    GeminiInteractionsAdapterOptions, GitlabProvider, MultiAdapterProvider, OllamaAdapter,
    OpenAiChatCompletionsAdapter, OpenAiChatCompletionsAdapterOptions, OpenAiResponsesAdapter,
    OpenAiResponsesAdapterOptions,
};

#[cfg(test)]
mod test_support;
