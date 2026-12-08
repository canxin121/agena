use super::{
    BTreeMap, PathBuf, ResolvedProviderConfig, RuntimeConfig, Serialize, SessionConfig, UiConfig,
};
use crate::PromptLayersConfig;
use crate::RuntimeTracingConfiguration;
use agena_domain::{ExecutionSelection, PermissionConfig};
use agena_plugin_host::PluginsConfig as PluginConfig;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
/// Source of a configuration layer.
pub enum ConfigSource {
    Default,
    File,
    Project,
    Environment,
    Cli,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
/// One applied configuration layer and its source.
pub struct AppliedLayer {
    pub source: ConfigSource,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
/// Metadata about how a configuration was resolved.
pub struct ConfigResolutionMeta {
    pub config_path: PathBuf,
    pub config_found: bool,
    pub project_config_path: PathBuf,
    pub project_config_found: bool,
    pub applied_layers: Vec<AppliedLayer>,
}

impl ConfigResolutionMeta {
    /// Build the stable layer/provenance projection from the concrete loader's
    /// source-presence facts. Runtime owns the order and wire descriptions;
    /// schema adapters only report which layers were present.
    pub fn from_layer_presence(
        config_path: PathBuf,
        config_found: bool,
        project_config_path: PathBuf,
        project_config_found: bool,
        environment_applied: bool,
        cli_override_count: usize,
    ) -> Self {
        let mut applied_layers = vec![AppliedLayer {
            source: ConfigSource::Default,
            description: "built-in defaults".to_owned(),
        }];
        if config_found {
            applied_layers.push(AppliedLayer {
                source: ConfigSource::File,
                description: format!("file:{}", config_path.display()),
            });
        }
        if project_config_found {
            applied_layers.push(AppliedLayer {
                source: ConfigSource::Project,
                description: format!("project:{}", project_config_path.display()),
            });
        }
        if environment_applied {
            applied_layers.push(AppliedLayer {
                source: ConfigSource::Environment,
                description: "process environment".to_owned(),
            });
        }
        if cli_override_count > 0 {
            applied_layers.push(AppliedLayer {
                source: ConfigSource::Cli,
                description: format!("{cli_override_count} cli override(s)"),
            });
        }
        Self {
            config_path,
            config_found,
            project_config_path,
            project_config_found,
            applied_layers,
        }
    }

    /// Returns human-readable descriptions of every applied configuration layer in precedence order.
    pub fn applied_layer_descriptions(&self) -> Vec<String> {
        self.applied_layers
            .iter()
            .map(|layer| layer.description.clone())
            .collect()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
/// A resolved configuration together with its metadata.
pub struct ConfigResolution {
    pub config: ResolvedConfig,
    pub meta: ConfigResolutionMeta,
}

/// Project the resolved configuration and its provenance for runtime clients and plugins.
pub fn config_resolution_json_value(
    resolution: &ConfigResolution,
) -> Result<serde_json::Value, serde_json::Error> {
    let mut value = serde_json::to_value(ConfigResolution {
        config: resolution.config.redacted_for_plugins(),
        meta: resolution.meta.clone(),
    })?;
    inject_resolved_default_selection(&mut value, &resolution.config.default_selection);
    Ok(value)
}

/// Project the resolved configuration with provider auth secrets redacted.
pub fn resolved_config_json_value(
    config: &ResolvedConfig,
) -> Result<serde_json::Value, serde_json::Error> {
    let mut value = serde_json::to_value(config.redacted_for_plugins())?;
    inject_resolved_default_selection(&mut value, &config.default_selection);
    Ok(value)
}

/// Re-materialize the typed global model selection into the effective JSON
/// document. It is kept out of the concrete `ResolvedConfig` serialization so
/// runtime consumers use the typed value while settings clients can continue
/// to read the stable `providers.default_selection` path.
fn inject_resolved_default_selection(
    value: &mut serde_json::Value,
    selection: &ExecutionSelection,
) {
    let providers = match value {
        serde_json::Value::Object(root) if root.contains_key("providers") => {
            root.get_mut("providers")
        }
        serde_json::Value::Object(root) => root
            .get_mut("config")
            .and_then(serde_json::Value::as_object_mut)
            .and_then(|config| config.get_mut("providers")),
        _ => None,
    };
    let Some(providers) = providers.and_then(serde_json::Value::as_object_mut) else {
        return;
    };

    if selection.is_empty() {
        return;
    }

    let mut default_selection = serde_json::Map::new();
    if let Some(provider) = selection
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        default_selection.insert(
            "provider".to_owned(),
            serde_json::Value::String(provider.to_owned()),
        );
    }
    if let Some(adapter) = selection
        .adapter
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        default_selection.insert(
            "adapter".to_owned(),
            serde_json::Value::String(adapter.to_owned()),
        );
    }
    if let Some(model) = selection
        .model
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        default_selection.insert(
            "model".to_owned(),
            serde_json::Value::String(model.to_owned()),
        );
    }
    if let Some(mode) = selection
        .thinking_mode
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        default_selection.insert(
            "thinking_mode".to_owned(),
            serde_json::Value::String(mode.to_owned()),
        );
    }
    if let Some(mode) = selection
        .speed_mode
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        default_selection.insert(
            "speed_mode".to_owned(),
            serde_json::Value::String(mode.to_owned()),
        );
    }
    if let Some(mode) = selection
        .verbosity
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        default_selection.insert(
            "verbosity".to_owned(),
            serde_json::Value::String(mode.to_owned()),
        );
    }
    if let Some(parallel_tool_calls) = selection.parallel_tool_calls {
        default_selection.insert(
            "parallel_tool_calls".to_owned(),
            serde_json::Value::Bool(parallel_tool_calls),
        );
    }
    providers.insert(
        "default_selection".to_owned(),
        serde_json::Value::Object(default_selection),
    );
}

#[derive(Debug, Clone, PartialEq, Serialize)]
/// Validated configuration used at runtime.
pub struct ResolvedConfig {
    #[serde(skip_serializing)]
    pub default_selection: ExecutionSelection,
    pub tracing: RuntimeTracingConfiguration,
    pub ui: UiConfig,
    pub runtime: RuntimeConfig,
    pub sandbox: bool,
    /// Resource declarations and command hints used only without MXC isolation.
    pub resource_guard: bool,
    pub session: SessionConfig,
    /// Factory role definitions, exposed separately so editors can reset overrides.
    pub builtin_profiles: BTreeMap<String, crate::AgentProfileConfig>,
    /// Complete role catalog after built-in, global and workspace composition.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub profiles: BTreeMap<String, crate::AgentProfileConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_subagent_profile: Option<String>,
    /// Both configuration prompt layers plus their fragment directories.
    #[serde(default, skip_serializing_if = "PromptLayersConfig::is_empty")]
    pub prompts: PromptLayersConfig,
    #[serde(default, skip_serializing_if = "PermissionConfig::is_empty")]
    pub permission: PermissionConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub permission_profile: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "agena_domain::AccessControlConfig::is_empty"
    )]
    pub access_control: agena_domain::AccessControlConfig,
    #[serde(default, skip_serializing_if = "agena_domain::AcpConfig::is_empty")]
    pub acp: agena_domain::AcpConfig,
    pub plugins: PluginConfig,
    pub providers: BTreeMap<String, ResolvedProviderConfig>,
}

impl ResolvedConfig {
    /// Return a configuration snapshot suitable for plugin-visible serialization.
    pub fn redacted_for_plugins(&self) -> Self {
        Self {
            providers: self
                .providers
                .iter()
                .map(|(id, provider)| (id.clone(), provider.redacted()))
                .collect(),
            ..self.clone()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RawConfig, apply_config_override};
    use agena_provider::REDACTED_CONFIG_VALUE;
    use serde_json::json;

    #[test]
    fn provider_auth_is_redacted_in_debug_and_plugin_visible_documents() {
        let mut raw: RawConfig = serde_json::from_value(json!({
            "providers": {
                "relay": {
                    "auth": {
                        "method": "core.api_key", "credential_id": "cred_relay",
                        "config": {"env_var": "RELAY_API_KEY", "region": " eu-west-3 ", "blank": " \t "}
                    },
                    "adapters": {"openai_responses": {"enabled": true}}
                },
                "sso": {
                    "auth": {"method": "acme.corp_sso", "credential_id": "cred_sso"},
                    "adapters": {"openai_responses": {"enabled": true}}
                }
            }
        })).unwrap();
        for expression in [
            "providers.relay.auth.config.inline_api_key=private-key-value",
            r#"providers.sso.auth.config.account={"roles":[{"Client-Secret":"private-client-value","name":"example"}],"active":true}"#,
        ] {
            let setting = expression.parse().unwrap();
            assert!(!format!("{setting:?}").contains("private-"));
            apply_config_override(&setting, &mut raw);
        }

        let config = raw.resolve().unwrap();
        let auth = &config.providers["relay"].auth;
        assert_eq!(auth.config_str("region"), Some("eu-west-3"));
        assert_eq!(auth.config_str("blank"), None);
        assert_eq!(auth.config_str("inline_api_key"), Some("private-key-value"));
        assert_eq!(config.providers["sso"].auth.config_str("account"), None);
        assert!(!format!("{config:?}").contains("private-"));

        let resolution = ConfigResolution {
            meta: ConfigResolutionMeta::from_layer_presence(
                PathBuf::new(),
                false,
                PathBuf::new(),
                false,
                false,
                2,
            ),
            config,
        };
        let redacted = resolution.config.redacted_for_plugins();
        let projected_with_meta = config_resolution_json_value(&resolution).unwrap();
        for document in [
            serde_json::to_value(&redacted).unwrap(),
            resolved_config_json_value(&resolution.config).unwrap(),
            projected_with_meta["config"].clone(),
        ] {
            let relay = &document["providers"]["relay"]["auth"];
            assert_eq!(relay["method"], "core.api_key");
            assert_eq!(relay["credential_id"], "cred_relay");
            assert_eq!(relay["config"]["inline_api_key"], REDACTED_CONFIG_VALUE);
            assert_eq!(relay["config"]["env_var"], "RELAY_API_KEY");
            assert_eq!(relay["config"]["region"], " eu-west-3 ");
            let sso = &document["providers"]["sso"]["auth"];
            assert_eq!(sso["method"], "acme.corp_sso");
            assert_eq!(sso["credential_id"], "cred_sso");
            assert_eq!(
                sso["config"]["account"],
                json!({
                    "roles": [{"Client-Secret": REDACTED_CONFIG_VALUE, "name": "example"}],
                    "active": true
                })
            );
            assert!(!document.to_string().contains("private-"));
        }
        assert_eq!(
            resolution.config.providers["relay"]
                .auth
                .config_str("inline_api_key"),
            Some("private-key-value")
        );
    }
}
