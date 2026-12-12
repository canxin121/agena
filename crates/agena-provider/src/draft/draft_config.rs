//! Editable provider settings and their configuration projections.

use std::{collections::BTreeMap, fmt};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::draft_validation::validate_adapter;
use super::{ProviderDraftValidationError, validate_provider_draft};
use crate::{
    AdapterDialectPatch, AuthMethodDescriptor, AuthMethodId, CredentialId, CredentialSummary,
    ProviderAdapterOverlay, ProviderAuthOverlay, ProviderConfiguredAdapterUserAgent,
    ProviderConfiguredAuth, ProviderConfiguredEditor, ProviderEndpointConfig,
    ProviderEndpointOverlay, ProviderNetworkConfig, ProviderNetworkOverlay, ProviderOverlay,
    ProviderProtocolPathsOverlay, redact_auth_config_map,
};

/// An explicit edit to a route's configured User-Agent.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProviderDraftUserAgentEdit {
    /// Clear the configured User-Agent.
    Default,
    /// Store a custom User-Agent.
    Custom { user_agent: String },
}

impl ProviderDraftUserAgentEdit {
    /// Returns the trimmed custom `User-Agent`, or `None` when resetting to the default.
    pub fn user_agent(&self) -> Option<&str> {
        match self {
            Self::Default => None,
            Self::Custom { user_agent } => Some(user_agent.trim()),
        }
    }
}

/// The selected method, vault reference, and non-secret settings.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderDraftAuth {
    pub method: AuthMethodId,
    pub credential_id: Option<CredentialId>,
    pub credential_summary: Option<CredentialSummary>,
    #[serde(default, with = "crate::auth_abi::public_auth_config")]
    pub config: BTreeMap<String, Value>,
}

impl fmt::Debug for ProviderDraftAuth {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProviderDraftAuth")
            .field("method", &self.method)
            .field("credential_id", &self.credential_id)
            .field("credential_summary", &self.credential_summary)
            .field("config", &redact_auth_config_map(&self.config))
            .finish()
    }
}

impl From<ProviderConfiguredAuth> for ProviderDraftAuth {
    fn from(auth: ProviderConfiguredAuth) -> Self {
        Self {
            method: auth.method,
            credential_id: auth.credential_id,
            credential_summary: auth.credential_summary,
            config: auth.config,
        }
    }
}

/// Editable network timeout settings staged in a provider draft.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderNetworkDraft {
    /// Response header and per-read/idle inactivity timeout in seconds.
    pub request_timeout_secs: u64,
    /// TCP/TLS connection timeout in seconds.
    pub connect_timeout_secs: u64,
}

impl Default for ProviderNetworkDraft {
    fn default() -> Self {
        let network = ProviderNetworkConfig::default();
        Self {
            request_timeout_secs: network.request_timeout_secs,
            connect_timeout_secs: network.connect_timeout_secs,
        }
    }
}

/// Editable per-adapter settings and staged `User-Agent` changes for a provider draft.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ProviderAdapterDraft {
    /// Adapter settings and model route overrides staged by the editor.
    pub settings: ProviderAdapterOverlay,
    /// An absent edit leaves the saved User-Agent setting in place.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user_agent_edit: Option<ProviderDraftUserAgentEdit>,
    /// Saved User-Agent settings presented to the editor.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub configured_user_agent: Option<ProviderConfiguredAdapterUserAgent>,
}

/// Editable draft representation of a provider configuration before validation and save.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderConfigDraft {
    /// Target provider identifier to create or save.
    pub provider_id: String,
    /// Existing provider identifier being edited or renamed, if any.
    pub source_provider_id: Option<String>,
    /// Whether the provider is enabled for model routing.
    pub enabled: bool,
    /// Base URL and protocol path overrides.
    pub endpoint: ProviderEndpointConfig,
    /// Selected authentication method, vault reference, and non-secret config.
    pub auth: ProviderDraftAuth,
    /// Optional dialect patch overriding protocol quirks.
    pub dialect: Option<AdapterDialectPatch>,
    /// Network timeout settings for provider requests.
    pub network: ProviderNetworkDraft,
    /// Per-adapter settings and `User-Agent` edits keyed by adapter ID.
    pub adapters: BTreeMap<String, ProviderAdapterDraft>,
}

impl ProviderConfigDraft {
    /// Creates a new empty provider draft with default endpoint, network, and `core.none` auth.
    pub fn new_empty() -> Self {
        Self {
            provider_id: String::new(),
            source_provider_id: None,
            enabled: true,
            endpoint: ProviderEndpointConfig::default(),
            auth: ProviderDraftAuth {
                method: AuthMethodId::core_none(),
                credential_id: None,
                credential_summary: None,
                config: BTreeMap::new(),
            },
            dialect: None,
            network: ProviderNetworkDraft::default(),
            adapters: BTreeMap::new(),
        }
    }

    /// Builds an editable draft initialized from an existing configured provider editor view.
    pub fn from_configured_editor(provider: ProviderConfiguredEditor) -> Self {
        Self {
            source_provider_id: Some(provider.provider_id.clone()),
            provider_id: provider.provider_id,
            enabled: provider.enabled,
            endpoint: provider.endpoint,
            auth: provider.auth.into(),
            dialect: provider.dialect,
            network: ProviderNetworkDraft {
                request_timeout_secs: provider.request_timeout_secs,
                connect_timeout_secs: provider.connect_timeout_secs,
            },
            adapters: provider
                .adapter_user_agents
                .into_iter()
                .map(|(id, saved)| {
                    (
                        id,
                        ProviderAdapterDraft {
                            configured_user_agent: Some(saved),
                            ..ProviderAdapterDraft::default()
                        },
                    )
                })
                .collect(),
        }
    }

    /// Build the provider patch with adapter settings prepared by the editor.
    pub fn to_provider_overlay_for_save(
        &self,
        adapters: BTreeMap<String, ProviderAdapterOverlay>,
        auth_method: Option<&AuthMethodDescriptor>,
    ) -> Result<ProviderOverlay, ProviderDraftValidationError> {
        validate_provider_draft(self, auth_method)?;
        for adapter_id in adapters.keys() {
            validate_adapter(adapter_id, None, auth_method)?;
        }
        let paths = &self.endpoint.protocol_paths;
        Ok(ProviderOverlay {
            enabled: Some(self.enabled),
            endpoint: ProviderEndpointOverlay {
                base_url: self.endpoint.base_url.clone(),
                protocol_paths: ProviderProtocolPathsOverlay {
                    openai: Some(paths.openai.clone()),
                    anthropic: Some(paths.anthropic.clone()),
                    gemini: Some(paths.gemini.clone()),
                },
            },
            auth: ProviderAuthOverlay {
                method: Some(self.auth.method.clone()),
                credential_id: self.auth.credential_id.clone(),
                config: self.auth.config.clone(),
            },
            dialect: self.dialect.clone(),
            network: ProviderNetworkOverlay {
                request_timeout_secs: Some(self.network.request_timeout_secs),
                connect_timeout_secs: Some(self.network.connect_timeout_secs),
            },
            adapters,
        })
    }
}

/// Live model discovery settings for explicitly selected draft adapters.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DraftProviderModelListingRequest {
    pub provider_id: String,
    pub source_provider_id: Option<String>,
    pub endpoint: ProviderEndpointConfig,
    pub auth: ProviderDraftAuth,
    pub dialect: Option<AdapterDialectPatch>,
    pub network: ProviderNetworkDraft,
    pub adapter_ids: Vec<String>,
    pub adapters: BTreeMap<String, ProviderAdapterDraft>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn draft_projects_saved_settings_and_round_trips_the_vault_reference() {
        let provider: ProviderConfiguredEditor = serde_json::from_value(json!({
            "provider_id": "saved-relay",
            "enabled": false,
            "endpoint": {"base_url": "https://relay.example"},
            "auth": {
                "method": "acme.corp_sso",
                "credential_id": "cred_saved",
                "credential_summary": {"kind_label": "Single sign-on"},
                "config": {"tenant": "engineering"}
            },
            "request_timeout_secs": 45,
            "connect_timeout_secs": 8,
            "adapter_user_agents": {
                "openai_responses": {
                    "user_agent": "existing/1",
                    "has_extra_user_agent_header": true
                }
            }
        }))
        .unwrap();
        let mut draft = ProviderConfigDraft::from_configured_editor(provider);
        assert_eq!(draft.source_provider_id.as_deref(), Some("saved-relay"));
        assert!(!draft.enabled);
        let adapter = draft.adapters.get_mut("openai_responses").unwrap();
        assert!(adapter.user_agent_edit.is_none());
        adapter.user_agent_edit = Some(ProviderDraftUserAgentEdit::Custom {
            user_agent: "staged/2".to_owned(),
        });
        adapter.settings.models = serde_json::from_value(json!({
            "example-model": {"enabled": false, "display_name": "Example model"}
        }))
        .unwrap();

        let wire = serde_json::to_value(&draft).unwrap();
        assert_eq!(wire["auth"]["credential_id"], "cred_saved");
        assert_eq!(
            wire["auth"]["credential_summary"]["kind_label"],
            "Single sign-on"
        );
        assert_eq!(
            wire["adapters"]["openai_responses"]["user_agent_edit"],
            json!({
                "mode": "custom", "user_agent": "staged/2"
            })
        );
        assert_eq!(
            wire["adapters"]["openai_responses"]["configured_user_agent"],
            json!({
                "user_agent": "existing/1", "has_extra_user_agent_header": true
            })
        );
        assert_eq!(wire["network"]["request_timeout_secs"], 45);
        assert_eq!(wire["network"]["connect_timeout_secs"], 8);
        assert_eq!(
            serde_json::from_value::<ProviderConfigDraft>(wire).unwrap(),
            draft
        );

        let adapters = draft
            .adapters
            .iter()
            .map(|(id, adapter)| (id.clone(), adapter.settings.clone()))
            .collect();
        let overlay = draft.to_provider_overlay_for_save(adapters, None).unwrap();
        assert_eq!(overlay.enabled, Some(false));
        assert_eq!(overlay.auth.credential_id, draft.auth.credential_id);
        assert_eq!(overlay.auth.config, draft.auth.config);
        assert!(!overlay.adapters["openai_responses"].models["example-model"].enabled);
        assert_eq!(overlay.network.request_timeout_secs, Some(45));
    }

    #[test]
    fn draft_wire_rejects_oauth_payloads_and_private_flow_state() {
        let mut draft = ProviderConfigDraft::new_empty();
        draft.provider_id = "example".to_owned();
        assert!(
            serde_json::to_value(&draft).unwrap()["adapters"]
                .as_object()
                .unwrap()
                .is_empty()
        );

        let mut wire = serde_json::to_value(&draft).unwrap();
        wire["auth"]["credential_payload"] = json!({"refresh_token": "private"});
        assert!(serde_json::from_value::<ProviderConfigDraft>(wire).is_err());

        for name in [
            "access_token",
            "refresh_token",
            "id_token",
            "pkce_verifier",
            "flow_state",
        ] {
            let config = json!({"options": [{(name): "private-value", "region": "us-east-1"}]});
            let mut wire = serde_json::to_value(&draft).unwrap();
            wire["auth"]["config"] = config.clone();
            assert!(serde_json::from_value::<ProviderConfigDraft>(wire).is_err());

            let mut unsafe_draft = draft.clone();
            unsafe_draft.auth.config = serde_json::from_value(config).unwrap();
            assert!(serde_json::to_value(&unsafe_draft).is_err());
            let redacted =
                serde_json::to_value(redact_auth_config_map(&unsafe_draft.auth.config)).unwrap();
            assert_eq!(redacted["options"][0][name], crate::REDACTED_CONFIG_VALUE);
            assert_eq!(redacted["options"][0]["region"], "us-east-1");
            assert!(!format!("{unsafe_draft:?}").contains("private-value"));
        }
    }
}
