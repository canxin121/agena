//! Provider and authentication wire values shared by every transport.

use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
};

use agena_domain::{ModelLifecycle, ModelPricing};
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub use agena_provider::{
    AdapterDialectPatch, AuthFlowDescriptor, AuthFlowKind, AuthMethodDescriptor, AuthMethodId,
    CredentialId, CredentialLifecycleState, CredentialSummary, OAuthCallbackMode,
    ProviderConfigDraft, ProviderEndpointConfig, PublicAuthFlowStep,
};

/// Response listing available provider authentication methods.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderAuthMethodsResponse {
    pub methods: Vec<AuthMethodDescriptor>,
}

/// Public metadata for one stored provider authentication credential.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderAuthCredentialResource {
    pub credential_id: CredentialId,
    pub method_id: AuthMethodId,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub owner_plugin: Option<String>,
    pub state: CredentialLifecycleState,
    pub summary: CredentialSummary,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bound_providers: Vec<String>,
    pub refresh_supported: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Response listing stored provider authentication credentials.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderAuthCredentialsResponse {
    pub credentials: Vec<ProviderAuthCredentialResource>,
}

/// Request payload to start an interactive provider authentication flow.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderAuthFlowStartRequest {
    pub method_id: AuthMethodId,
    pub flow_id: String,
    #[serde(default)]
    pub config: BTreeMap<String, Value>,
    #[serde(default)]
    pub form_values: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub redirect_uri: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_provider_id: Option<String>,
    #[serde(default)]
    pub staged: bool,
}

impl fmt::Debug for ProviderAuthFlowStartRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProviderAuthFlowStartRequest")
            .field("method_id", &self.method_id)
            .field("flow_id", &self.flow_id)
            .field("staged", &self.staged)
            .finish_non_exhaustive()
    }
}

/// Request payload to continue or poll an in-progress provider auth flow.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderAuthFlowContinueRequest {
    #[serde(default)]
    pub form_values: BTreeMap<String, Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub callback_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<String>,
    #[serde(default)]
    pub poll: bool,
}

impl fmt::Debug for ProviderAuthFlowContinueRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ProviderAuthFlowContinueRequest")
            .field("poll", &self.poll)
            .finish_non_exhaustive()
    }
}

/// Public response for one step of a provider authentication flow.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderAuthFlowResponse {
    pub flow_id: String,
    pub method_id: AuthMethodId,
    pub step: PublicAuthFlowStep,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub credential: Option<ProviderAuthCredentialResource>,
}

/// Form field identifier reported by Provider Studio validation errors.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderStudioValidationField {
    ProviderId,
    EndpointBaseUrl,
    AuthMethod,
    AuthConfig,
    Credential,
    Adapter,
    UserAgent,
    Model,
    Dialect,
    General,
}

/// Field-level validation error returned by Provider Studio save operations.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderStudioValidationProblem {
    pub field: ProviderStudioValidationField,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    pub message: String,
}

/// An API problem with the field-level detail needed by Provider Studio.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderStudioSaveValidationResponse {
    pub problem: agena_failure::UserProblem,
    pub validation: ProviderStudioValidationProblem,
}

/// Outcome of a Provider Studio save or delete operation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ProviderStudioSaveResult {
    ProviderDraftSaved {
        provider_id: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        promoted_credential_id: Option<CredentialId>,
    },
    AdapterSaved {
        provider_id: String,
        adapter_id: String,
    },
    ModelSaved {
        provider_id: String,
        adapter_id: String,
        model_id: String,
    },
    ProviderDeleted {
        provider_id: String,
    },
    AdapterDeleted {
        provider_id: String,
        adapter_id: String,
    },
    ModelDeleted {
        provider_id: String,
        adapter_id: String,
        model_id: String,
    },
}

/// Request to probe models for an unsaved Provider Studio draft.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderStudioDraftModelsRequest {
    pub draft: ProviderConfigDraft,
    #[serde(default)]
    pub adapter_ids: Vec<String>,
}

/// Request to build an editable model draft for Provider Studio.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderStudioModelDraftRequest {
    pub draft: ProviderConfigDraft,
    pub adapter_id: String,
    pub model_id: String,
    #[serde(default)]
    pub provider_model: Option<ProviderModelResource>,
}

/// Editable model draft value together with optional catalog defaults.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderStudioModelDraftResponse {
    pub value: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_defaults: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_model_id: Option<String>,
}

/// Request to apply or clear a catalog template on a model draft.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderStudioCatalogTemplateRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model_id: Option<String>,
    pub catalog_model_id: String,
    pub model_value: Value,
    #[serde(default)]
    pub clear: bool,
}

/// Request to persist a full Provider Studio provider draft and selected routes.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderStudioSaveDraftRequest {
    pub draft: ProviderConfigDraft,
    #[serde(default)]
    pub adapter_models: Vec<ProviderAdapterModelsResource>,
    #[serde(default)]
    pub selected_adapter_ids: Vec<String>,
    #[serde(default)]
    pub selected_model_keys: BTreeSet<String>,
    #[serde(default)]
    pub model_config_values: BTreeMap<String, Value>,
}

/// Request to persist a single adapter configuration in Provider Studio.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderStudioSaveAdapterRequest {
    pub draft: ProviderConfigDraft,
    pub adapter: ProviderAdapterModelsResource,
}

/// Request to persist a single model configuration in Provider Studio.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderStudioSaveModelRequest {
    pub draft: ProviderConfigDraft,
    pub adapter_id: String,
    pub model_id: String,
    pub value: Value,
}

/// Request to delete a provider and optionally its bound credential.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderStudioDeleteProviderRequest {
    pub provider_id: String,
    #[serde(default)]
    pub delete_credential: bool,
}

/// Request to delete one adapter from a provider draft.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderStudioDeleteAdapterRequest {
    pub draft: ProviderConfigDraft,
    pub adapter_id: String,
}

/// Request to delete one model from a provider adapter draft.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderStudioDeleteModelRequest {
    pub draft: ProviderConfigDraft,
    pub adapter_id: String,
    pub model_id: String,
}

/// AWS profile names available to the server's provider configuration.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AwsProfileNamesResponse {
    #[serde(default)]
    pub profiles: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Summary of one provider adapter.
pub struct ProviderAdapterSummaryResource {
    pub adapter_id: String,
    pub enabled: bool,
    pub configured_model_count: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Summary of a provider and its adapters.
pub struct ProviderSummaryResource {
    pub provider_id: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub adapters: Vec<ProviderAdapterSummaryResource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_method: Option<AuthMethodId>,
    #[serde(default)]
    pub availability: ProviderAvailabilityStatus,
}

/// Current runtime availability status of a configured provider.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ProviderAvailabilityStatus {
    #[default]
    Available,
    Unavailable {
        reason: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Models of a provider.
pub struct ProviderModelsResponse {
    pub provider_id: String,
    pub models: Vec<ProviderModelResource>,
}

/// A provider/model route projected into the public protocol. Runtime model
/// selection, provider clients, and capability evaluation stay outside this
/// DTO; clients receive only serializable route metadata.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderModelResource {
    pub provider_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter_id: Option<String>,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub catalog_model_id: Option<String>,
    /// Catalog entry this route is explicitly matched to, if one was chosen.
    /// Unlike `catalog_model_id`, which reports what the catalog resolved to
    /// for this listing, this is stored configuration: the studio can show the
    /// route's own match after a reload and tell it apart from a suggestion.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned_catalog_model_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_name: Option<String>,
    #[serde(default = "default_true")]
    pub native_compaction: bool,
    #[serde(default)]
    pub capabilities: ProviderModelCapabilitiesResource,
    #[serde(
        default,
        skip_serializing_if = "ProviderModelMetadataResource::is_empty"
    )]
    pub metadata: ProviderModelMetadataResource,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub thinking_modes: Vec<ProviderModelThinkingModeResource>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub speed_modes: BTreeMap<String, ProviderModelSpeedModeResource>,
}

impl ProviderModelResource {
    /// Construct the minimal public projection for a configured route when
    /// discovery has not supplied capability metadata yet.
    pub fn configured(adapter_id: impl Into<String>, id: impl Into<String>) -> Self {
        Self {
            provider_id: String::new(),
            adapter_id: Some(adapter_id.into()),
            id: id.into(),
            catalog_model_id: None,
            pinned_catalog_model_id: None,
            display_name: None,
            native_compaction: true,
            capabilities: ProviderModelCapabilitiesResource::default(),
            metadata: ProviderModelMetadataResource::default(),
            thinking_modes: Vec::new(),
            speed_modes: BTreeMap::new(),
        }
    }
}

const fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
/// Whether a model capability is supported.
pub enum CapabilitySupportResource {
    Supported,
    Unsupported,
    #[default]
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
/// Capabilities of a provider model (input modalities and features).
pub struct ProviderModelCapabilitiesResource {
    #[serde(default = "capability_supported")]
    pub text_input: CapabilitySupportResource,
    #[serde(default)]
    pub image_input: CapabilitySupportResource,
    #[serde(default)]
    pub document_input: CapabilitySupportResource,
    #[serde(default)]
    pub audio_input: CapabilitySupportResource,
    #[serde(default)]
    pub video_input: CapabilitySupportResource,
    #[serde(default)]
    pub file_input: CapabilitySupportResource,
    #[serde(default)]
    pub tool_calling: CapabilitySupportResource,
    #[serde(default)]
    pub streaming: CapabilitySupportResource,
    #[serde(default)]
    pub reasoning: CapabilitySupportResource,
    #[serde(default)]
    pub structured_output: CapabilitySupportResource,
    #[serde(default = "capability_supported")]
    pub temperature_supported: CapabilitySupportResource,
}

const fn capability_supported() -> CapabilitySupportResource {
    CapabilitySupportResource::Supported
}

impl Default for ProviderModelCapabilitiesResource {
    fn default() -> Self {
        Self {
            text_input: CapabilitySupportResource::Supported,
            image_input: CapabilitySupportResource::Unknown,
            document_input: CapabilitySupportResource::Unknown,
            audio_input: CapabilitySupportResource::Unknown,
            video_input: CapabilitySupportResource::Unknown,
            file_input: CapabilitySupportResource::Unknown,
            tool_calling: CapabilitySupportResource::Unknown,
            streaming: CapabilitySupportResource::Unknown,
            reasoning: CapabilitySupportResource::Unknown,
            structured_output: CapabilitySupportResource::Unknown,
            temperature_supported: CapabilitySupportResource::Supported,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
/// Metadata of a provider model (lifecycle, context window, pricing).
pub struct ProviderModelMetadataResource {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<ModelLifecycle>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge_cutoff: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_updated: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_weights: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_parallel_tool_calls: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_verbosity: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_verbosity: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verbosity_levels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_default_verbosity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_temperature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_top_p: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_top_k: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_reasoning_interleaved: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_reasoning_field: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_modalities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<ModelPricing>,
}

impl ProviderModelMetadataResource {
    /// Returns `true` when every optional metadata field is unset or empty.
    pub fn is_empty(&self) -> bool {
        self.lifecycle.is_none()
            && self.context_window_tokens.is_none()
            && self.max_input_tokens.is_none()
            && self.max_output_tokens.is_none()
            && self.description.is_none()
            && self.knowledge_cutoff.is_none()
            && self.release_date.is_none()
            && self.last_updated.is_none()
            && self.open_weights.is_none()
            && self.supports_parallel_tool_calls.is_none()
            && self.supports_verbosity.is_none()
            && self.default_verbosity.is_none()
            && self.verbosity_levels.is_empty()
            && self.provider_default_verbosity.is_none()
            && self.default_temperature.is_none()
            && self.default_top_p.is_none()
            && self.default_top_k.is_none()
            && self.assistant_reasoning_interleaved.is_none()
            && self.assistant_reasoning_field.is_none()
            && self.output_modalities.is_empty()
            && self.pricing.is_none()
    }
}

// These protocol values are shared with the domain; no runtime behavior or
// credential storage is part of the types.
pub use agena_domain::{
    ModelSpeedModeRequestOverride as ProviderModelRequestOverrideResource,
    ReasoningEffort as ReasoningEffortResource, ThinkingDisplay as ThinkingDisplayResource,
    ThinkingRequest as ThinkingRequestResource,
};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
/// A thinking mode offered by a model.
pub struct ProviderModelThinkingModeResource {
    #[serde(
        default,
        rename = "default",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub is_default: bool,
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preset: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<ThinkingRequestResource>,
    #[serde(
        default,
        skip_serializing_if = "ProviderModelRequestOverrideResource::is_empty"
    )]
    pub request_override: ProviderModelRequestOverrideResource,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub adapter_overrides: BTreeMap<String, ProviderModelRequestOverrideResource>,
}

impl ProviderModelThinkingModeResource {
    /// The stable selector exposed to users and persisted in execution
    /// preferences. Mirrors `agena_domain::ModelThinkingMode::selector`: a
    /// non-empty `preset` wins; otherwise the selector derives from the
    /// request shape (effort name or `off` for a disabled mode).
    pub fn selector(&self) -> Option<std::borrow::Cow<'_, str>> {
        if let Some(name) = self
            .preset
            .as_deref()
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            return Some(std::borrow::Cow::Borrowed(name));
        }
        match self.thinking.as_ref() {
            Some(ThinkingRequestResource::Disabled) => Some(std::borrow::Cow::Borrowed("off")),
            Some(ThinkingRequestResource::Effort { effort })
            | Some(ThinkingRequestResource::Adaptive {
                effort: Some(effort),
                ..
            }) => Some(std::borrow::Cow::Borrowed(effort.as_ref())),
            Some(ThinkingRequestResource::Budget { .. })
            | Some(ThinkingRequestResource::Adaptive { effort: None, .. })
            | None => None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
/// A speed mode offered by a model.
pub struct ProviderModelSpeedModeResource {
    #[serde(
        default,
        rename = "default",
        skip_serializing_if = "std::ops::Not::not"
    )]
    pub is_default: bool,
    pub display_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "ProviderModelRequestOverrideResource::is_empty"
    )]
    pub request_override: ProviderModelRequestOverrideResource,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub adapter_overrides: BTreeMap<String, ProviderModelRequestOverrideResource>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
/// Adapter model probe result for one adapter.
pub struct ProviderAdapterModelsResource {
    pub adapter_id: String,
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_base_url: Option<String>,
    pub models: Vec<ProviderModelResource>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failure: Option<agena_failure::UserProblem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// Response containing provider adapter model probes.
pub struct ProviderAdapterModelsResponse {
    pub provider_id: String,
    pub adapters: Vec<ProviderAdapterModelsResource>,
}

#[cfg(test)]
mod tests {
    use agena_provider::AuthFlowStep;
    use serde::{Serialize, de::DeserializeOwned};
    use serde_json::{from_value, json, to_value};

    use super::*;

    fn round_trip<T: DeserializeOwned + Serialize>(wire: Value) -> T {
        let value: T = from_value(wire.clone()).unwrap();
        assert_eq!(to_value(&value).unwrap(), wire);
        value
    }

    fn credential_wire() -> Value {
        json!({
            "credential_id": "cred_example",
            "method_id": "acme.sso",
            "state": {"state": "active"},
            "summary": {
                "kind_label": "Single sign-on", "account_label": "Example Account",
                "account_id": null, "enterprise_host": null, "expires_at_ms": null, "detail": null
            },
            "refresh_supported": true,
            "created_at_ms": 1000,
            "updated_at_ms": 2000
        })
    }

    #[test]
    fn methods_response_preserves_provider_abi_descriptors() {
        round_trip::<ProviderAuthMethodsResponse>(json!({
            "methods": [{
                "id": "acme.sso",
                "display_name": "Example SSO",
                "description": "Sign in to Example",
                "owner_plugin": "acme.sso",
                "requires_credential": true,
                "config_schema": {"version": 1, "root": {
                    "id": "root", "path": "", "title": "Settings", "required": true,
                    "default": {}, "constraints": {}, "sensitive": false, "secret": false,
                    "kind": "object", "fields": []
                }},
                "login_flows": [{
                    "id": "browser", "label": "Sign in", "description": null,
                    "kind": "oauth_browser", "input_schema": null
                }],
                "compatible_protocols": ["openai_responses"],
                "supports_request_signing": false,
                "supports_model_discovery": false,
                "supports_refresh": true,
                "dialect": null,
                "allowed_auth_origins": ["https://login.example.test"],
                "allowed_endpoint_hosts": []
            }]
        }));
    }

    #[test]
    fn credential_listing_round_trips_active_and_staged_metadata() {
        let active = credential_wire();
        let mut staged = active.clone();
        staged["credential_id"] = json!("cred_staged");
        staged["state"] = json!({"state": "staged", "expires_at_ms": 5000});
        staged["owner_plugin"] = json!("acme.sso");
        staged["bound_providers"] = json!(["example"]);

        round_trip::<ProviderAuthCredentialsResponse>(json!({"credentials": [active, staged]}));

        let mut private = credential_wire();
        private["credential_payload"] = json!({"refresh_token": "private-token"});
        assert!(from_value::<ProviderAuthCredentialResource>(private).is_err());
    }

    #[test]
    fn flow_responses_project_browser_state_and_completed_credentials() {
        let browser = AuthFlowStep::OpenBrowser {
            flow_state: json!({"pkce_verifier": "private-verifier"}),
            authorize_url: "https://login.example.test/authorize".to_owned(),
            state: "callback-state".to_owned(),
            callback_mode: OAuthCallbackMode::Loopback,
            callback_port_hint: Some(1455),
            instructions: None,
        };
        let mut response = ProviderAuthFlowResponse {
            flow_id: "flow_example".to_owned(),
            method_id: "acme.sso".parse().unwrap(),
            step: browser.into_public(None).unwrap(),
            credential: None,
        };
        let wire = json!({
            "flow_id": "flow_example", "method_id": "acme.sso",
            "step": {"kind": "open_browser", "authorize_url": "https://login.example.test/authorize",
                "state": "callback-state", "callback_mode": "loopback",
                "callback_port_hint": 1455, "instructions": null}
        });
        assert_eq!(to_value(&response).unwrap(), wire);
        round_trip::<ProviderAuthFlowResponse>(wire);

        let credential: ProviderAuthCredentialResource = from_value(credential_wire()).unwrap();
        let completed = AuthFlowStep::Completed {
            credential_payload: json!({"access_token": "private-token"}),
            summary: credential.summary.clone(),
            principal_fingerprint: "private-principal".to_owned(),
        };
        response.step = completed
            .into_public(Some(credential.credential_id.clone()))
            .unwrap();
        response.credential = Some(credential);

        let wire = json!({
            "flow_id": "flow_example", "method_id": "acme.sso",
            "step": {"kind": "completed", "credential_id": "cred_example",
                "summary": credential_wire()["summary"]},
            "credential": credential_wire()
        });
        assert_eq!(to_value(response).unwrap(), wire);
        round_trip::<ProviderAuthFlowResponse>(wire);
    }

    #[test]
    fn flow_requests_default_omitted_fields_and_redact_debug_output() {
        let start: ProviderAuthFlowStartRequest =
            from_value(json!({"method_id": "core.api_key", "flow_id": "key"})).unwrap();
        assert_eq!(
            to_value(start).unwrap(),
            json!({
                "method_id": "core.api_key", "flow_id": "key",
                "config": {}, "form_values": {}, "staged": false
            })
        );
        let start = round_trip::<ProviderAuthFlowStartRequest>(json!({
            "method_id": "core.api_key", "flow_id": "key", "staged": true,
            "config": {"credential": "private-config"}, "form_values": {"key": "private-form"},
            "redirect_uri": "https://example.test/callback?code=private-redirect",
            "target_provider_id": "example"
        }));
        let continuation: ProviderAuthFlowContinueRequest = from_value(json!({})).unwrap();
        assert_eq!(
            to_value(continuation).unwrap(),
            json!({"form_values": {}, "poll": false})
        );
        let continuation = round_trip::<ProviderAuthFlowContinueRequest>(json!({
            "form_values": {"key": "private-form"}, "poll": true,
            "callback_url": "https://example.test/callback?code=private-callback",
            "code": "private-code", "state": "private-state"
        }));
        let debug = format!("{start:?} {continuation:?}");
        for secret in [
            "private-config",
            "private-form",
            "private-redirect",
            "private-callback",
            "private-code",
            "private-state",
        ] {
            assert!(!debug.contains(secret));
        }

        for field in ["flow_state", "pkce_verifier", "device_code"] {
            assert!(
                from_value::<ProviderAuthFlowContinueRequest>(json!({
                    (field): "private"
                }))
                .is_err()
            );
        }
    }

    #[test]
    fn provider_summary_defaults_to_available_and_round_trips_unavailable_reasons() {
        let summary: ProviderSummaryResource =
            from_value(json!({"provider_id": "example"})).unwrap();
        assert_eq!(
            to_value(summary).unwrap(),
            json!({
                "provider_id": "example", "availability": {"state": "available"}
            })
        );
        round_trip::<ProviderSummaryResource>(json!({
            "provider_id": "example",
            "auth_method": "acme.sso",
            "availability": {"state": "unavailable", "reason": "Credential missing"}
        }));
    }
}
