//! Provider authentication methods, interactive login flows, OAuth helpers, and credential vault.

/// Interactive login flow execution engine and state management.
pub mod flows;
/// Built-in OAuth and device-code helpers for supported providers.
pub mod oauth;
/// Authentication method trait, plugin RPC adapter, and method registry.
pub mod registry;
/// Host-owned encrypted/file-backed credential vault with optimistic CAS updates.
pub mod vault;

pub use flows::{
    AuthFlowContinueInput, AuthFlowEngine, AuthFlowError, AuthFlowExecutionResult,
    AuthFlowStartInput,
};
pub use oauth::{
    OpenAiRefreshTokenRequirement, exchange_gitlab_oauth_code, exchange_openai_oauth_code,
    poll_copilot_device_code, poll_openai_headless_device_code, refresh_gitlab_token,
    refresh_openai_token, start_copilot_device_code, start_gitlab_oauth,
    start_openai_browser_oauth, start_openai_headless_device_code,
};
pub use registry::{
    AuthMethodRegistry, PluginAuthMethodAdapter, PluginAuthRegistrationError, ProviderAuthMethod,
    validate_endpoint_override,
};
pub use vault::{
    CREDENTIAL_VAULT_NAMESPACE, CredentialVault, DEFAULT_STAGED_CREDENTIAL_TTL_MS,
    StoredCredential, StoredCredentialMetadata,
};

#[cfg(test)]
mod tests;
