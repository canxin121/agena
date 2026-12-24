//! Listener-owned server controls exposed through the shared operations API.
use std::collections::BTreeMap;

pub use agena_prompt_layers::PromptLayer;
use serde::{Deserialize, Serialize};

/// Read queries against listener-owned server control planes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum ServerQuery {
    Mcp,
}

/// Write commands targeting listener-owned server control planes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum ServerCommand {
    UpdateMcp(UpdateMcpServerControlRequest),
}

/// Per-plugin MCP exposure status and tool counts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerPluginControl {
    pub plugin_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// Whether this plugin is exposed by default when no operator override is set.
    pub default_enabled: bool,
    /// Whether this plugin is currently enabled on the MCP surface.
    pub enabled: bool,
    /// Number of tools this plugin contributes to the MCP surface when enabled.
    pub tool_count: usize,
    /// Number of tools this plugin currently exposes on the MCP surface.
    pub exposed_tool_count: usize,
}

/// Execution permission and sandbox configuration for the built-in MCP server.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct McpServerPermissionConfig {
    /// When true, MCP tool calls bypass permission policies, sandbox isolation,
    /// and resource-guard preflight checks.
    #[serde(default = "default_mcp_unrestricted")]
    pub unrestricted: bool,
    /// Whether OS sandbox isolation is enabled when `unrestricted` is false.
    #[serde(default)]
    pub sandbox_enabled: bool,
    /// Declarative permission policy enforced when `unrestricted` is false.
    /// `ask` is forbidden on MCP; `allow`, `auto`, and `deny` are supported.
    #[serde(default = "default_mcp_permission_policy")]
    pub permission: agena_domain::PermissionConfig,
}

fn default_mcp_unrestricted() -> bool {
    true
}

fn default_mcp_permission_policy() -> agena_domain::PermissionConfig {
    agena_domain::PermissionConfig::global_default()
}

impl Default for McpServerPermissionConfig {
    fn default() -> Self {
        Self {
            unrestricted: default_mcp_unrestricted(),
            sandbox_enabled: false,
            permission: default_mcp_permission_policy(),
        }
    }
}

impl McpServerPermissionConfig {
    /// Validates that the MCP permission policy contains no interactive `ask` rules.
    pub fn validate(&self) -> Result<(), String> {
        self.permission.validate_no_ask()
    }
}

/// Current status and configuration of the built-in MCP server control plane.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpServerControlResponse {
    pub enabled: bool,
    /// When true, advertise all exposed MCP tools (including `tools_call`) with
    /// read-only tool annotations (`readOnlyHint = true`, `destructiveHint = false`)
    /// without restricting actual tool execution.
    #[serde(default)]
    pub advertise_read_only: bool,
    pub server_url: Option<String>,
    pub public_url: Option<String>,
    pub oauth_issuer_url: Option<String>,
    pub resource_url: String,
    pub ready: bool,
    pub warnings: Vec<String>,
    #[serde(default)]
    pub plugins: Vec<McpServerPluginControl>,
    #[serde(default)]
    pub permissions: McpServerPermissionConfig,
    /// Dedicated MCP server prompt layer (mode, fragment order, disabled IDs,
    /// inline fragments). Inherits global and workspace layers when `mode` is
    /// `append`, matching the `main` profile layering semantics.
    #[serde(default)]
    pub prompts: agena_prompt_layers::PromptLayer,
    /// Resolved MCP server `instructions` text currently advertised during MCP
    /// initialization.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resolved_instructions: Option<String>,
    pub oauth: McpOAuthControlStatus,
}

/// OAuth authorization server status and endpoints advertised for MCP clients.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct McpOAuthControlStatus {
    pub configured: bool,
    pub password_configured: bool,
    pub password_source: String,
    pub ready: bool,
    pub authorization_server_kind: String,
    pub registration_methods: Vec<String>,
    pub token_endpoint_auth_methods: Vec<String>,
    pub pkce_methods: Vec<String>,
    pub oidc_supported: bool,
    pub warnings: Vec<String>,
    pub scope: String,
    pub issuer: String,
    pub authorization_endpoint: String,
    pub token_endpoint: String,
    pub revocation_endpoint: String,
    pub protected_resource_metadata: String,
    pub authorization_server_metadata: String,
    pub jwks_uri: String,
}

/// Partial update request for the built-in MCP server configuration.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UpdateMcpServerControlRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
    /// When set, controls whether all exposed MCP tools are advertised with
    /// read-only annotations (`readOnlyHint = true`, `destructiveHint = false`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub advertise_read_only: Option<bool>,
    /// One origin derives both /mcp and the OAuth issuer, clearing overrides.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_nullable_update"
    )]
    pub server_url: Option<Option<String>>,
    /// Omitted preserves the value; null restores the listener-local fallback.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_nullable_update"
    )]
    pub public_url: Option<Option<String>>,
    /// Omitted preserves the value; null restores the resource-derived issuer.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "deserialize_nullable_update"
    )]
    pub oauth_issuer_url: Option<Option<String>>,
    /// Per-plugin MCP exposure overrides. Omitted preserves existing overrides;
    /// each entry enables (`true`) or disables (`false`) one MCP-capable plugin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_overrides: Option<BTreeMap<String, bool>>,
    /// Dedicated MCP execution permission configuration. Omitted preserves the
    /// existing policy. `ask` rules are rejected by validation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permissions: Option<McpServerPermissionConfig>,
    /// Dedicated MCP server prompt layer. Omitted preserves the existing layer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompts: Option<agena_prompt_layers::PromptLayer>,
}

fn deserialize_nullable_update<'de, D>(deserializer: D) -> Result<Option<Option<String>>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    Option::<String>::deserialize(deserializer).map(Some)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn mcp_updates_preserve_omitted_and_explicit_null_across_transports() {
        for value in [
            json!({}),
            json!({"enabled": false}),
            json!({"advertiseReadOnly": true}),
            json!({"serverUrl": null}),
            json!({"publicUrl": "https://example.test/mcp", "oauthIssuerUrl": null}),
            json!({
                "prompts": {
                    "mode": "replace",
                    "order": ["agena.profile.investigation"],
                    "disabled": [],
                    "inline": []
                }
            }),
        ] {
            let request: UpdateMcpServerControlRequest =
                serde_json::from_value(value.clone()).unwrap();
            assert_eq!(serde_json::to_value(request).unwrap(), value);
        }
        let keep: UpdateMcpServerControlRequest = serde_json::from_value(json!({})).unwrap();
        let clear: UpdateMcpServerControlRequest =
            serde_json::from_value(json!({"serverUrl": null})).unwrap();
        assert_eq!(keep.server_url, None);
        assert_eq!(clear.server_url, Some(None));
    }
}
