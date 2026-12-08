//! Typed control-plane operations shared by HTTP and plugin clients.
//!
//! Each request names an application operation. Transport authentication and
//! browser redirect handling stay at the transport boundary.
pub mod marketplace;
pub mod provider;
pub mod settings;

use agena_domain::mcp_connections::*;
use agena_skills::source::{
    SkillCreateRequest, SkillEnabledRequest, SkillInstallRequest, SkillResourceWriteRequest,
    SkillUpdateRequest, SkillValidationRequest,
};
use marketplace::*;
use provider::{
    CredentialId, ProviderAuthFlowContinueRequest, ProviderAuthFlowStartRequest,
    ProviderStudioCatalogTemplateRequest, ProviderStudioDeleteAdapterRequest,
    ProviderStudioDeleteModelRequest, ProviderStudioDeleteProviderRequest,
    ProviderStudioDraftModelsRequest, ProviderStudioModelDraftRequest,
    ProviderStudioSaveAdapterRequest, ProviderStudioSaveDraftRequest,
    ProviderStudioSaveModelRequest,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use settings::*;

/// Control-plane read queries across settings, providers, auth, catalog, MCP,
/// skills, plugins, marketplace, usage, and runtime diagnostics.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "domain", content = "request", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ManagementQuery {
    Settings(SettingsQuery),
    Providers(ProviderQuery),
    Auth(AuthQuery),
    ModelCatalog(ModelCatalogQuery),
    Mcp(McpQuery),
    Skills(SkillsQuery),
    Plugins(PluginQuery),
    Marketplace(MarketplaceQuery),
    RuntimeTasks,
    RuntimeMetrics,
    RuntimeDiagnostics,
    Usage(UsageQuery),
    OperatorTools,
}

/// Control-plane write commands across settings, providers, auth, catalog,
/// MCP, skills, plugins, marketplace, and runtime lifecycle.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "domain", content = "request", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ManagementCommand {
    Settings(SettingsCommand),
    Providers(ProviderCommand),
    Auth(AuthCommand),
    ModelCatalogRefresh,
    Mcp(McpCommand),
    Skills(SkillsCommand),
    Plugins(PluginCommand),
    Marketplace(MarketplaceCommand),
    ReloadRuntime,
    CancelRuntimeTask {
        task_id: String,
    },
    InvokeOperatorTool {
        workspace_id: i64,
        tool: String,
        #[serde(default)]
        input: Option<Value>,
    },
    PermissionRulesBatch(PermissionRuleBatchRequest),
}

/// Read operations on configuration settings layers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum SettingsQuery {
    Get(ConfigSettingsGetInput),
    GetLayer {
        layer: ConfigSettingsLayer,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_id: Option<i64>,
        input: ConfigSettingsGetInput,
    },
    Sources {
        paths: Vec<String>,
    },
    List(ConfigSettingsListInput),
    Resolved,
    Validate(ConfigSettingsValidateInput),
}

/// Write operations on configuration settings layers.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum SettingsCommand {
    Set(ConfigSettingsSetInput),
    SetLayer {
        layer: ConfigSettingsLayer,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_id: Option<i64>,
        input: ConfigSettingsSetInput,
    },
    Patch(ConfigSettingsPatchInput),
    Delete(ConfigSettingsDeleteInput),
    DeleteLayer {
        layer: ConfigSettingsLayer,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        workspace_id: Option<i64>,
        input: ConfigSettingsDeleteInput,
    },
}

/// Read operations for provider configuration, discovery, and Provider Studio.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ProviderQuery {
    ConfiguredAdapterModels {
        provider_id: String,
    },
    AwsProfiles,
    Draft {
        #[serde(default)]
        provider_id: Option<String>,
    },
    DraftModels(ProviderStudioDraftModelsRequest),
    ModelDraft(ProviderStudioModelDraftRequest),
    CatalogTemplate(ProviderStudioCatalogTemplateRequest),
}

/// Write operations for saving or deleting provider, adapter, and model configs.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum ProviderCommand {
    SaveDraft(ProviderStudioSaveDraftRequest),
    SaveAdapter(ProviderStudioSaveAdapterRequest),
    SaveModel(ProviderStudioSaveModelRequest),
    DeleteProvider(ProviderStudioDeleteProviderRequest),
    DeleteAdapter(ProviderStudioDeleteAdapterRequest),
    DeleteModel(ProviderStudioDeleteModelRequest),
}

/// Read operations for provider authentication methods and stored credentials.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum AuthQuery {
    Methods,
    ListCredentials,
    GetCredential { credential_id: CredentialId },
}

/// Write operations for credential lifecycle and interactive auth flows.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum AuthCommand {
    DeleteCredential {
        credential_id: CredentialId,
    },
    RefreshCredential {
        credential_id: CredentialId,
    },
    StartFlow(ProviderAuthFlowStartRequest),
    ContinueFlow {
        flow_id: String,
        request: ProviderAuthFlowContinueRequest,
    },
    CancelFlow {
        flow_id: String,
    },
}

/// Read operations against the model catalog.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum ModelCatalogQuery {
    List {
        #[serde(default)]
        q: String,
        #[serde(default)]
        origin: Option<String>,
        #[serde(default)]
        offset: usize,
        #[serde(default)]
        limit: Option<usize>,
    },
    Lookup {
        model_ids: Vec<String>,
    },
    Match {
        model_ids: Vec<String>,
    },
}

/// Read operations for configured MCP connections and their capabilities.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum McpQuery {
    List,
    Get {
        id: String,
    },
    PreviewImport(McpImportPreviewRequest),
    Capabilities {
        id: String,
        kind: String,
        #[serde(default)]
        cursor: Option<String>,
    },
    ReadResource {
        id: String,
        request: McpResourceReadRequest,
    },
    GetPrompt {
        id: String,
        request: McpPromptGetRequest,
    },
}

/// Write and auth operations for configured MCP connections.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum McpCommand {
    Create(McpConnectionCreateRequest),
    Update {
        id: String,
        request: McpConnectionUpdateRequest,
    },
    Remove {
        id: String,
        expected_revision: String,
    },
    SetEnabled {
        id: String,
        request: McpConnectionEnabledRequest,
    },
    SetBridgeEnabled(McpBridgeEnabledRequest),
    Import(McpImportRequest),
    Reconnect {
        id: String,
    },
    Test {
        id: String,
    },
    SetCredential {
        id: String,
        token: String,
    },
    DeleteCredential {
        id: String,
    },
    StartAuth {
        id: String,
        request: McpOAuthStartRequest,
    },
    CompleteAuth {
        id: String,
        request: McpOAuthCompleteRequest,
    },
    CancelAuth {
        id: String,
        flow_id: String,
    },
    Logout {
        id: String,
    },
}

/// Read and validation operations for workspace or global skills.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum SkillsQuery {
    List {
        #[serde(default)]
        workspace_id: Option<i64>,
    },
    Get {
        #[serde(default)]
        workspace_id: Option<i64>,
        id: String,
    },
    Resource {
        #[serde(default)]
        workspace_id: Option<i64>,
        id: String,
        path: String,
    },
    Validate {
        #[serde(default)]
        workspace_id: Option<i64>,
        request: SkillValidationRequest,
    },
    PreviewInstall {
        #[serde(default)]
        workspace_id: Option<i64>,
        request: SkillInstallRequest,
    },
}

/// Write, enablement, resource, and installation operations for skills.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum SkillsCommand {
    Create {
        #[serde(default)]
        workspace_id: Option<i64>,
        request: SkillCreateRequest,
    },
    Update {
        #[serde(default)]
        workspace_id: Option<i64>,
        id: String,
        request: SkillUpdateRequest,
    },
    Delete {
        #[serde(default)]
        workspace_id: Option<i64>,
        id: String,
        expected_revision: String,
    },
    SetEnabled {
        #[serde(default)]
        workspace_id: Option<i64>,
        id: String,
        request: SkillEnabledRequest,
    },
    WriteResource {
        #[serde(default)]
        workspace_id: Option<i64>,
        id: String,
        request: SkillResourceWriteRequest,
    },
    DeleteResource {
        #[serde(default)]
        workspace_id: Option<i64>,
        id: String,
        path: String,
        expected_revision: String,
    },
    Install {
        #[serde(default)]
        workspace_id: Option<i64>,
        request: SkillInstallRequest,
    },
}

/// Read operations for installed plugins, tool changes, logs, and web pages.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum PluginQuery {
    List,
    Get {
        plugin_id: String,
    },
    Settings {
        plugin_id: String,
    },
    Architecture,
    Surface,
    ToolChanges {
        #[serde(default)]
        after_generation: Option<u64>,
        #[serde(default)]
        limit: Option<usize>,
    },
    Logs {
        plugin_id: String,
        #[serde(default)]
        after_seq: Option<u64>,
        #[serde(default)]
        limit: Option<usize>,
    },
    WebSettings {
        plugin_id: String,
        page_id: String,
        generation: String,
    },
}

/// Write and invocation operations for plugins and plugin web surfaces.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum PluginCommand {
    SetSettings {
        plugin_id: String,
        settings: Value,
    },
    InvokeTool {
        plugin_id: String,
        tool_id: String,
        input: Value,
        #[serde(default)]
        session_id: Option<i64>,
    },
    InvokeCommand {
        plugin_id: String,
        command_id: String,
        input: Value,
        #[serde(default)]
        session_id: Option<i64>,
        #[serde(default)]
        slash: Option<String>,
        #[serde(default)]
        raw: String,
    },
    SetWebSettings {
        plugin_id: String,
        page_id: String,
        generation: String,
        settings: Value,
    },
    InvokeWebCommand {
        plugin_id: String,
        page_id: String,
        generation: String,
        command_id: String,
        input: Value,
        #[serde(default)]
        session_id: Option<i64>,
    },
}

/// Read operations against the plugin marketplace.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum MarketplaceQuery {
    Search(MarketplaceSearchRequest),
    Installed,
    Outdated,
}

/// Write operations (sync, install, uninstall, upgrade) against the marketplace.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum MarketplaceCommand {
    Sync(MarketplaceRegistryRequest),
    Install(MarketplaceInstallRequest),
    Uninstall(MarketplaceUninstallRequestBody),
    Upgrade(MarketplaceUpgradeRequest),
}

/// Usage filters preserve the HTTP date/CSV grammar in the shared service.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct UsageQuery {
    #[serde(default)]
    pub period: Option<agena_domain::UsagePeriod>,
    #[serde(default)]
    pub from: Option<String>,
    #[serde(default)]
    pub to: Option<String>,
    #[serde(default)]
    pub provider: Option<String>,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(default)]
    pub session: Option<String>,
    #[serde(default)]
    pub include_subagents: Option<bool>,
    #[serde(default)]
    pub timezone_offset_minutes: Option<i32>,
}

/// Batch mutation request targeting a set of persisted permission rules.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PermissionRuleBatchRequest {
    pub rule_ids: Vec<i64>,
    pub scope: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<i64>,
    #[serde(default)]
    pub session_id: Option<i64>,
    pub operation: PermissionRuleBatchOperation,
}

/// Operation to apply to each rule in a `PermissionRuleBatchRequest`.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PermissionRuleBatchOperation {
    Delete,
    SetMode {
        mode: crate::resource::PermissionMode,
    },
}

impl ManagementQuery {
    /// Returns the target session ID when this management query is session-scoped.
    pub fn session_id(&self) -> Option<i64> {
        None
    }
}

impl ManagementCommand {
    /// Returns the target session ID when this management command is session-scoped.
    pub fn session_id(&self) -> Option<i64> {
        match self {
            Self::Plugins(
                PluginCommand::InvokeTool { session_id, .. }
                | PluginCommand::InvokeCommand { session_id, .. }
                | PluginCommand::InvokeWebCommand { session_id, .. },
            ) => *session_id,
            Self::PermissionRulesBatch(request) => request.session_id,
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{from_value, json, to_value};

    #[test]
    fn provider_auth_management_round_trips_credential_and_flow_operations() {
        for request in [
            json!({"method": "methods"}),
            json!({"method": "list_credentials"}),
            json!({"method": "get_credential", "params": {"credential_id": "cred_example"}}),
        ] {
            let wire = json!({"domain": "auth", "request": request});
            let query: ManagementQuery = from_value(wire.clone()).unwrap();
            assert_eq!(to_value(query).unwrap(), wire);
        }

        for request in [
            json!({"method": "delete_credential", "params": {"credential_id": "cred_example"}}),
            json!({"method": "refresh_credential", "params": {"credential_id": "cred_example"}}),
            json!({"method": "start_flow", "params": {
                "method_id": "core.api_key", "flow_id": "key",
                "config": {}, "form_values": {"api_key": "fixture-key"}, "staged": true
            }}),
            json!({"method": "continue_flow", "params": {
                "flow_id": "flow_example", "request": {"form_values": {}, "poll": true}
            }}),
            json!({"method": "cancel_flow", "params": {"flow_id": "flow_example"}}),
        ] {
            let wire = json!({"domain": "auth", "request": request});
            let command: ManagementCommand = from_value(wire.clone()).unwrap();
            assert_eq!(to_value(command).unwrap(), wire);
        }
    }

    #[test]
    fn management_rejects_removed_provider_operations_and_invalid_credential_ids() {
        for wire in [
            json!({"domain": "auth", "request": {"method": "list"}}),
            json!({"domain": "auth", "request": {
                "method": "get_credential", "params": {"credential_id": "invalid/id"}
            }}),
            json!({"domain": "providers", "request": {
                "method": "configured_models", "params": {"provider_id": "example"}
            }}),
        ] {
            assert!(from_value::<ManagementQuery>(wire).is_err());
        }

        let draft = to_value(agena_provider::ProviderConfigDraft::new_empty()).unwrap();
        for wire in [
            json!({"domain": "auth", "request": {
                "method": "set_api_key", "params": {"provider_id": "example", "api_key": "fixture-key"}
            }}),
            json!({"domain": "providers", "request": {
                "method": "start_draft_auth", "params": {"draft": draft}
            }}),
            json!({"domain": "providers", "request": {
                "method": "continue_draft_auth", "params": {"draft": draft}
            }}),
        ] {
            assert!(from_value::<ManagementCommand>(wire).is_err());
        }
    }

    #[test]
    fn management_settings_keeps_flat_edit_options_and_false_values() {
        let request: ManagementCommand = serde_json::from_value(json!({
            "domain": "settings", "request": {
                "method": "set_layer", "params": {
                    "layer": "workspace",
                    "input": {"path": "session.max_turns", "value": 7,
                        "expected_revision": "r1", "dry_run": true,
                        "validate": false, "reload": false}
                }
            }
        }))
        .unwrap();
        let ManagementCommand::Settings(SettingsCommand::SetLayer { layer, input, .. }) = &request
        else {
            panic!("settings command")
        };
        assert_eq!(*layer, ConfigSettingsLayer::Workspace);
        assert_eq!(input.options.expected_revision.as_deref(), Some("r1"));
        assert!(input.options.dry_run);
        assert!(!input.options.validate);
        assert!(!input.options.reload);
        let encoded = serde_json::to_value(request).unwrap();
        assert_eq!(encoded["request"]["params"]["input"]["reload"], false);
        assert!(
            encoded["request"]["params"]["input"]
                .get("options")
                .is_none()
        );
    }

    #[test]
    fn management_rejects_unknown_operations_and_wrong_typed_identifiers() {
        for input in [
            json!({"domain":"mcp","request":{"method":"unknown"}}),
            json!({"domain":"skills","request":{"method":"get","params":{"id":"test","workspace_id":"wrong"}}}),
            json!({"domain":"plugins","request":{"method":"logs","params":{"plugin_id":"test","after_seq":-1}}}),
        ] {
            assert!(serde_json::from_value::<ManagementQuery>(input).is_err());
        }
        let command: ManagementCommand = serde_json::from_value(json!({
            "domain":"permission_rules_batch", "request": {
                "rule_ids":[1,2], "scope":"global",
                "operation":{"action":"set_mode","mode":"ask"}
            }
        }))
        .unwrap();
        assert!(matches!(
            command,
            ManagementCommand::PermissionRulesBatch(PermissionRuleBatchRequest {
                operation: PermissionRuleBatchOperation::SetMode {
                    mode: crate::resource::PermissionMode::Ask
                },
                ..
            })
        ));
    }
}
