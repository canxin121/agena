mod manager;
mod oauth;
mod refresh;
mod store;

pub use manager::AuthManager;
pub use oauth::{
    OpenAiRefreshTokenRequirement, exchange_gitlab_oauth_code, exchange_openai_oauth_code,
    poll_copilot_device_code, poll_openai_headless_device_code, refresh_gitlab_token,
    refresh_openai_token, start_copilot_device_code, start_gitlab_oauth,
    start_openai_browser_oauth, start_openai_headless_device_code,
};
pub(crate) use refresh::{refresh_oauth_credential, validate_oauth_refresh_target};
pub use store::AuthStore;
pub(crate) use store::{run_auth_store_operation, with_auth_store_write};
