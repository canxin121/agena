pub mod flows;
pub mod oauth;
pub mod registry;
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
