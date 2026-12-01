//! Shared environment-variable credential lookup for bundled plugins.

use agena_plugin_host::sdk::{PluginError, Result as SdkResult};

pub fn env_secret(env_name: &str, provider: &str) -> SdkResult<String> {
    let env_name = env_name.trim();
    if env_name.is_empty() {
        return Err(PluginError::invalid_params(format!(
            "{provider} api_key_env must not be empty"
        )));
    }
    std::env::var(env_name)
        .ok()
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            PluginError::internal(format!(
                "{provider} API credential is unavailable; set environment variable {env_name}"
            ))
        })
}
