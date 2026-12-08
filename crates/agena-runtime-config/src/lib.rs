//! # agena-runtime-config
//!
//! Stable configuration contracts for runtime composition.
//!
//! This crate owns the layered configuration schema, loader, validation, and
//! settings-mutation services consumed during runtime bootstrap and hot reload:
//!
//! - **Layered loading & resolution** ([`config`], [`config_values`],
//!   [`config_override`], [`config_environment`], [`config_paths`]): merges
//!   built-in defaults, global `agena.json`, workspace `.agena/agena.json`,
//!   process environment variables, and CLI `--set` overrides into a validated
//!   [`ResolvedConfig`] with provenance metadata ([`ConfigResolutionMeta`]).
//! - **Agent profiles & prompt layers** ([`agent_profiles`], [`prompts`]):
//!   resolves built-in and user-defined role profiles with inheritance and
//!   validates global/workspace prompt fragment libraries.
//! - **Runtime settings & projection services**
//!   ([`runtime_configuration_service`], [`runtime_config_settings_service`]):
//!   exposes read-only redacted configuration snapshots and path-based
//!   layered settings edits for CLI, TUI, and API callers.
//! - **Subsystem configs** ([`lsp_config`], [`mcp_config`],
//!   [`mcp_connections`], [`config_error`]): typed LSP/MCP plugin schemas,
//!   MCP connection store management, and shared configuration errors.

/// Agent profile schemas, inheritance resolution, and workspace validation.
pub mod agent_profiles;
mod builtin_profiles;
/// Layered configuration loading, raw schema parsing, overrides, and file edits.
pub mod config;
/// Configuration load, parse, validation, and settings error types.
pub mod config_error;
mod config_file;
/// Parsed CLI `--set` configuration override expressions and load requests.
pub mod config_override;
/// Resolved, validated configuration value types for providers and runtime.
pub mod config_values;
/// Typed configuration schema for the built-in LSP plugin (`agena.lsp`).
pub mod lsp_config;
/// Typed configuration schema and validation for the built-in MCP plugin (`agena.mcp`).
pub mod mcp_config;
/// Managed MCP connection catalog, CRUD, redaction, and import helpers.
pub mod mcp_connections;
/// Global and workspace prompt layer configuration and fragment library I/O.
pub mod prompts;
/// Path-based runtime settings read, write, patch, delete, and validate service.
pub mod runtime_config_settings_service;
/// Read-only effective runtime configuration snapshot service.
pub mod runtime_configuration_service;

/// Environment variable and storage-layout abstraction for configuration loading.
pub mod config_environment;
/// Default global and project configuration file and workspace root paths.
pub mod config_paths;

pub use agent_profiles::{
    AgentProfileConfig, AgentProfileContext, AgentProfileMode, ProjectInstructionsMode,
    ResolvedAgentProfile, check_agent_profile_libraries, resolve_agent_profile,
    validate_agent_profile_name,
};
pub use builtin_profiles::{DEFAULT_SUBAGENT_PROFILE, MAIN_AGENT_PROFILE, builtin_agent_profiles};
pub use config::raw::{ProviderKind, normalize_settings_document};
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
    delete_fragment, load_library, parse_fragment, render_fragment, resolve_mcp_instructions,
    write_fragment,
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
