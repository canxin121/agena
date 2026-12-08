//! Runtime-owned LSP plugin configuration values.

use std::collections::BTreeMap;

use agena_plugin_host::PluginsConfig;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// Canonical plugin identifier for the built-in LSP plugin.
pub const LSP_PLUGIN_ID: &str = "agena.lsp";

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
/// LSP server configuration.
pub struct LspConfig {
    pub defaults: LspServerDefaultsConfig,
    /// Custom servers and overrides of built-in servers, keyed by name.
    pub servers: BTreeMap<String, LspServerConfig>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
/// Default settings applied to all LSP servers.
pub struct LspServerDefaultsConfig {
    #[serde(default)]
    pub env: BTreeMap<String, String>,
    #[serde(default)]
    pub root_markers: Vec<String>,
    #[serde(default)]
    #[schemars(schema_with = "agena_plugin_host::sdk::bounded_json_schema")]
    pub initialization_options: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
/// Configuration of one LSP server.
pub struct LspServerConfig {
    /// Remove this server from routing, including a built-in server with the same name.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub disabled: bool,
    pub process: LspServerProcessConfig,
    pub routing: LspServerRoutingConfig,
    pub session: LspServerSessionConfig,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
/// Process settings of an LSP server.
pub struct LspServerProcessConfig {
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
/// Routing settings of an LSP server.
pub struct LspServerRoutingConfig {
    #[serde(default)]
    pub file_extensions: Vec<String>,
    #[serde(default)]
    pub root_markers: Vec<String>,
    /// Override the language identifier sent for an extension.
    pub language_ids: BTreeMap<String, String>,
    /// Prefer the outermost marker within the workspace.
    pub prefer_outermost_root: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(default, deny_unknown_fields)]
/// Per-session settings of an LSP server.
pub struct LspServerSessionConfig {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(schema_with = "agena_plugin_host::sdk::bounded_json_schema")]
    pub initialization_options: Option<serde_json::Value>,
    /// Settings returned to the server through workspace/configuration.
    #[schemars(schema_with = "agena_plugin_host::sdk::bounded_json_schema")]
    pub configuration: Option<serde_json::Value>,
}

/// Extracts and deserializes `LspConfig` from the `agena.lsp` entry in `plugins`.
pub fn lsp_config_from_plugins(plugins: &PluginsConfig) -> Result<LspConfig, String> {
    let Some(configured_plugin) = plugins.list.get(LSP_PLUGIN_ID) else {
        return Ok(LspConfig::default());
    };
    if configured_plugin.disabled() || configured_plugin.settings().is_null() {
        return Ok(LspConfig::default());
    }
    serde_json::from_value(configured_plugin.settings().clone())
        .map_err(|error| format!("plugins.list.\"{LSP_PLUGIN_ID}\".settings: {error}"))
}
