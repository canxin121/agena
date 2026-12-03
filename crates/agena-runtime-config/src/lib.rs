//! # agena-runtime-config
//!
//! Stable configuration contracts for runtime composition.
//!
//! Defines the configuration model (`agena.json` + environment overlays):
//! typed config values ([`config_values`]), environment handling
//! ([`config_environment`]), CLI `--set` overrides ([`config_override`]),
//! path resolution ([`config_paths`]), error types ([`config_error`]), and
//! the services that read and resolve configuration at runtime
//! ([`runtime_configuration_service`], [`runtime_config_settings_service`]).
//! LSP and MCP plugin configuration live in [`lsp_config`] and
//! [`mcp_config`].

pub mod agent_profiles;
mod builtin_profiles;
pub mod config;
pub mod config_error;
mod config_file;
pub mod config_override;
pub mod config_values;
pub mod lsp_config;
pub mod mcp_config;
pub mod mcp_connections;
pub mod network_config_migration;
pub mod prompts;
pub mod runtime_config_settings_service;
pub mod runtime_configuration_service;

pub mod config_environment;
pub mod config_paths;

pub use agent_profiles::{
    AgentProfileConfig, AgentProfileContext, AgentProfileMode, ProjectInstructionsMode,
    ResolvedAgentProfile, check_agent_profile_libraries, resolve_agent_profile,
    validate_agent_profile_name,
};
pub use builtin_profiles::{DEFAULT_SUBAGENT_PROFILE, MAIN_AGENT_PROFILE, builtin_agent_profiles};
pub use config::raw::{
    ProviderKind, normalize_execution_settings_document, normalize_settings_document,
};
pub use config::{
    ConfigLoader, RawConfig, RawConfigFile, RawTracingConfig, RawUiConfig, apply_config_override,
    delete_layered_file_setting, list_file_settings, list_json_path, parse_settings_path,
    patch_layered_file_settings, read_file_setting, set_layered_file_setting, validate_config_text,
    validate_layered_config_text, validate_layered_file_settings,
};
pub use config_environment::{ConfigEnvironment, ProcessEnvironment};
pub use config_error::ConfigError;
pub use config_error::*;
pub use config_file::{with_config_file_write_lock, write_config_file_atomically};
pub use config_override::{
    ConfigOverride, LoadConfigRequest, RuntimeConfigOverrideError,
    parse_config_override_expressions,
};
pub use config_paths::{default_config_path, project_config_path, try_default_workspace_root};
pub use config_values::*;
pub use lsp_config::*;
pub use mcp_config::*;
pub use prompts::{
    FragmentIssue, FragmentLibrary, ModelPromptConfig, PromptLayersConfig, PromptScopeConfig,
    delete_fragment, load_library, parse_fragment, render_fragment, write_fragment,
};
pub use runtime_config_settings_service::*;
pub use runtime_configuration_service::*;

/// Process-level tracing values consumed by runtime bootstrap and config
/// resolution. Database connection setup remains owned by `agena-runtime`.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct RuntimeTracingConfiguration {
    pub filter: String,
    pub database: String,
    pub adapter: String,
}

impl Default for RuntimeTracingConfiguration {
    fn default() -> Self {
        Self {
            filter: "info".to_owned(),
            database: "error".to_owned(),
            adapter: "off".to_owned(),
        }
    }
}
