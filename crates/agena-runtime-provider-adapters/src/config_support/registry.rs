//! Compose configured adapters with the host's auth registry and credential vault.

mod auth_resolution;
mod model_listing;
mod provider_registry;
mod tool_connection;

pub use agena_runtime_provider::config_support::{
    ProviderAdapterModelsResult, ProviderAdapterModelsTarget, draft_provider_adapter_models_target,
    saved_provider_adapter_models_target,
};
pub use model_listing::{list_provider_adapter_models, provider_model_discovery_targets};
pub use provider_registry::{ProviderRegistryBuildReport, build_provider_registry_from_configs};
pub use tool_connection::{ProviderToolConnection, resolve_provider_tool_connection};

#[cfg(test)]
mod discovery_tests;
#[cfg(test)]
mod gitlab_auth_tests;
#[cfg(test)]
mod plugin_auth_tests;
#[cfg(test)]
mod tool_connection_tests;
