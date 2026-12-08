//! Built-in OAuth 2.0 and device-code authorization flows for supported providers.

/// GitHub Copilot device-code authentication helpers.
pub mod copilot;
/// GitLab OAuth authorization-code and token-refresh helpers.
pub mod gitlab;
/// OpenAI browser OAuth, headless device-code, and token-refresh helpers.
pub mod openai;
/// Shared OAuth PKCE, state, and HTTP token-exchange utilities.
pub mod shared;

pub use copilot::{poll_copilot_device_code, start_copilot_device_code};
pub use gitlab::{exchange_gitlab_oauth_code, refresh_gitlab_token, start_gitlab_oauth};
pub use openai::{
    OpenAiRefreshTokenRequirement, exchange_openai_oauth_code, poll_openai_headless_device_code,
    refresh_openai_token, start_openai_browser_oauth, start_openai_headless_device_code,
};
