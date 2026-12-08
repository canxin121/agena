//! Provider authentication RPCs between the host and an auth plugin, with a
//! separate flow-step representation for clients.

use std::{borrow::Cow, collections::BTreeMap, fmt};

use agena_domain::Model;
use agena_plugin_contracts::{MAX_JSON_ESCAPE_BYTES, MAX_JSON_ESCAPE_DEPTH, SettingsContract};
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{AdapterDialectPatch, AuthMethodId, CredentialId};

/// RPC service name exposed by provider-authentication plugins.
pub const PROVIDER_AUTH_SERVICE: &str = "agena.provider_auth";
/// Wire API version for `PROVIDER_AUTH_SERVICE`.
pub const PROVIDER_AUTH_API_VERSION: u32 = 1;

/// Interaction pattern used by a provider authentication login flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthFlowKind {
    /// Structured form input (e.g., API key or service key entry).
    Form,
    /// Browser-based OAuth authorization code flow.
    #[serde(rename = "oauth_browser")]
    OAuthBrowser,
    /// OAuth device-code authorization flow.
    #[serde(rename = "oauth_device")]
    OAuthDevice,
    /// Passive probe of external ambient credentials (e.g., ADC or CLI tokens).
    ExternalProbe,
}

/// Metadata describing one selectable login flow offered by an auth method.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthFlowDescriptor {
    pub id: String,
    pub label: String,
    pub description: Option<String>,
    pub kind: AuthFlowKind,
    #[schemars(with = "Option<BoundedAuthObject>")]
    pub input_schema: Option<SettingsContract>,
}

/// Metadata describing a registered provider authentication method and its
/// supported login flows, protocols, and endpoint constraints.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthMethodDescriptor {
    pub id: AuthMethodId,
    pub display_name: String,
    pub description: String,
    pub owner_plugin: Option<String>,
    pub requires_credential: bool,
    /// Contract for the method's non-secret configuration.
    #[schemars(with = "BoundedAuthObject")]
    pub config_schema: SettingsContract,
    pub login_flows: Vec<AuthFlowDescriptor>,
    /// An empty list supports all standard HTTP adapters.
    pub compatible_protocols: Vec<String>,
    pub supports_request_signing: bool,
    pub supports_model_discovery: bool,
    pub supports_refresh: bool,
    pub dialect: Option<AdapterDialectPatch>,
    pub allowed_auth_origins: Vec<String>,
    pub allowed_endpoint_hosts: Vec<String>,
}

impl AuthMethodDescriptor {
    /// Returns `true` if this auth method can be used with `protocol`.
    pub fn supports_protocol(&self, protocol: &str) -> bool {
        if self.compatible_protocols.is_empty() {
            matches!(
                protocol,
                "openai_responses"
                    | "openai_chat_completions"
                    | "anthropic"
                    | "gemini"
                    | "gemini_interactions"
                    | "ollama"
            )
        } else {
            self.compatible_protocols.iter().any(|id| id == protocol)
        }
    }
}

/// Non-secret account and expiry information suitable for client display.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct CredentialSummary {
    pub kind_label: String,
    pub account_label: Option<String>,
    pub account_id: Option<String>,
    pub enterprise_host: Option<String>,
    pub expires_at_ms: Option<i64>,
    pub detail: Option<String>,
}

/// Lifecycle state of a credential record stored in the auth vault.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "state", rename_all = "snake_case", deny_unknown_fields)]
pub enum CredentialLifecycleState {
    /// Permanently saved and bound to one or more provider configurations.
    Active,
    /// Temporarily staged during an in-progress setup flow until `expires_at_ms`.
    Staged { expires_at_ms: i64 },
}

/// Delivery mechanism for an OAuth browser redirect callback.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum OAuthCallbackMode {
    /// Localhost loopback HTTP listener captures the redirect automatically.
    Loopback,
    /// User manually pastes the redirect URL or authorization code.
    ManualPaste,
}

/// A flow result on the host-to-plugin transport. The host retains opaque
/// state between calls and stores completed credentials in the vault.
#[derive(Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[allow(
    clippy::large_enum_variant,
    reason = "the v1 ABI carries SettingsContract by value"
)]
pub enum AuthFlowStep {
    PromptForm {
        #[schemars(with = "BoundedAuthJson")]
        flow_state: Value,
        title: String,
        description: Option<String>,
        #[schemars(with = "BoundedAuthObject")]
        schema: SettingsContract,
    },
    OpenBrowser {
        #[schemars(with = "BoundedAuthJson")]
        flow_state: Value,
        authorize_url: String,
        state: String,
        callback_mode: OAuthCallbackMode,
        callback_port_hint: Option<u16>,
        instructions: Option<String>,
    },
    ShowDeviceCode {
        #[schemars(with = "BoundedAuthJson")]
        flow_state: Value,
        verification_uri: String,
        verification_uri_complete: Option<String>,
        user_code: String,
        interval_secs: u64,
        expires_in_secs: u64,
    },
    Pending {
        #[schemars(with = "BoundedAuthJson")]
        flow_state: Value,
        interval_secs: Option<u64>,
        message: Option<String>,
    },
    Completed {
        #[schemars(with = "BoundedAuthJson")]
        credential_payload: Value,
        summary: CredentialSummary,
        principal_fingerprint: String,
    },
    Failed {
        message: String,
        retryable: bool,
    },
}

impl AuthFlowStep {
    /// Project the result for a client. A completed step needs the ID of the
    /// credential already written to the vault.
    pub fn into_public(self, credential_id: Option<CredentialId>) -> Option<PublicAuthFlowStep> {
        Some(match self {
            Self::PromptForm {
                title,
                description,
                schema,
                ..
            } => PublicAuthFlowStep::PromptForm {
                title,
                description,
                schema,
            },
            Self::OpenBrowser {
                authorize_url,
                state,
                callback_mode,
                callback_port_hint,
                instructions,
                ..
            } => PublicAuthFlowStep::OpenBrowser {
                authorize_url,
                state,
                callback_mode,
                callback_port_hint,
                instructions,
            },
            Self::ShowDeviceCode {
                verification_uri,
                verification_uri_complete,
                user_code,
                interval_secs,
                expires_in_secs,
                ..
            } => PublicAuthFlowStep::ShowDeviceCode {
                verification_uri,
                verification_uri_complete,
                user_code,
                interval_secs,
                expires_in_secs,
            },
            Self::Pending {
                interval_secs,
                message,
                ..
            } => PublicAuthFlowStep::Pending {
                interval_secs,
                message,
            },
            Self::Completed { summary, .. } => PublicAuthFlowStep::Completed {
                credential_id: credential_id?,
                summary,
            },
            Self::Failed { message, retryable } => {
                PublicAuthFlowStep::Failed { message, retryable }
            }
        })
    }
}

impl fmt::Debug for AuthFlowStep {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        let kind = match self {
            Self::PromptForm { .. } => "PromptForm",
            Self::OpenBrowser { .. } => "OpenBrowser",
            Self::ShowDeviceCode { .. } => "ShowDeviceCode",
            Self::Pending { .. } => "Pending",
            Self::Completed { .. } => "Completed",
            Self::Failed { .. } => "Failed",
        };
        formatter
            .debug_struct("AuthFlowStep")
            .field("kind", &kind)
            .finish_non_exhaustive()
    }
}

/// Client-safe projection of `AuthFlowStep` with opaque plugin `flow_state`
/// and secret `credential_payload` stripped.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
#[allow(
    clippy::large_enum_variant,
    reason = "the v1 ABI carries SettingsContract by value"
)]
pub enum PublicAuthFlowStep {
    PromptForm {
        title: String,
        description: Option<String>,
        #[schemars(with = "BoundedAuthObject")]
        schema: SettingsContract,
    },
    OpenBrowser {
        authorize_url: String,
        state: String,
        callback_mode: OAuthCallbackMode,
        callback_port_hint: Option<u16>,
        instructions: Option<String>,
    },
    ShowDeviceCode {
        verification_uri: String,
        verification_uri_complete: Option<String>,
        user_code: String,
        interval_secs: u64,
        expires_in_secs: u64,
    },
    Pending {
        interval_secs: Option<u64>,
        message: Option<String>,
    },
    Completed {
        credential_id: CredentialId,
        summary: CredentialSummary,
    },
    Failed {
        message: String,
        retryable: bool,
    },
}

/// Trigger reason supplied when resolving or refreshing request credentials.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthResolveReason {
    /// First credential resolution for a request or cache miss.
    Initial,
    /// Cached credential is approaching its expiration window.
    ExpiringSoon,
    /// Upstream rejected a prior request with HTTP 401 Unauthorized.
    Unauthorized401,
    /// Explicit operator-initiated credential refresh.
    ManualRefresh,
}

/// Empty request payload for `describe` on `PROVIDER_AUTH_SERVICE`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderAuthDescribeRequest {}

/// Response listing the authentication methods provided by a plugin.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProviderAuthDescribeResponse {
    pub methods: Vec<AuthMethodDescriptor>,
}

/// Request to begin an interactive or external-probe authentication flow.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthFlowStartRequest {
    pub method_id: AuthMethodId,
    pub flow_id: String,
    #[schemars(with = "BTreeMap<String, BoundedAuthJson>")]
    pub config: BTreeMap<String, Value>,
    #[schemars(with = "BTreeMap<String, BoundedAuthJson>")]
    pub form_values: BTreeMap<String, Value>,
    pub redirect_uri: Option<String>,
    #[schemars(with = "Option<BoundedAuthJson>")]
    pub existing_credential_payload: Option<Value>,
}

impl fmt::Debug for AuthFlowStartRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AuthFlowStartRequest")
            .field("method_id", &self.method_id)
            .field("flow_id", &self.flow_id)
            .finish_non_exhaustive()
    }
}

/// Request to advance an in-progress authentication flow with user input,
/// callback parameters, or a polling tick.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthFlowContinueRequest {
    pub method_id: AuthMethodId,
    pub flow_id: String,
    #[schemars(with = "BoundedAuthJson")]
    pub flow_state: Value,
    #[schemars(with = "BTreeMap<String, BoundedAuthJson>")]
    pub config: BTreeMap<String, Value>,
    #[schemars(with = "BTreeMap<String, BoundedAuthJson>")]
    pub form_values: BTreeMap<String, Value>,
    pub callback_url: Option<String>,
    pub code: Option<String>,
    pub state: Option<String>,
    pub poll: bool,
}

impl fmt::Debug for AuthFlowContinueRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AuthFlowContinueRequest")
            .field("method_id", &self.method_id)
            .field("flow_id", &self.flow_id)
            .field("poll", &self.poll)
            .finish_non_exhaustive()
    }
}

/// Request to resolve headers, query parameters, or endpoint overrides for
/// outbound provider API calls.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthResolveRequest {
    pub method_id: AuthMethodId,
    #[schemars(with = "BTreeMap<String, BoundedAuthJson>")]
    pub config: BTreeMap<String, Value>,
    #[schemars(with = "Option<BoundedAuthJson>")]
    pub credential_payload: Option<Value>,
    pub force_refresh: bool,
    pub reason: AuthResolveReason,
}

impl fmt::Debug for AuthResolveRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AuthResolveRequest")
            .field("method_id", &self.method_id)
            .field("force_refresh", &self.force_refresh)
            .field("reason", &self.reason)
            .finish_non_exhaustive()
    }
}

/// Resolved authentication material returned by a provider auth plugin.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthResolveResponse {
    pub headers: BTreeMap<String, String>,
    pub query_params: BTreeMap<String, String>,
    pub endpoint_override: Option<String>,
    pub expires_at_ms: Option<i64>,
    pub principal_fingerprint: String,
    #[schemars(with = "Option<BoundedAuthJson>")]
    pub updated_credential_payload: Option<Value>,
    pub updated_summary: Option<CredentialSummary>,
}

impl fmt::Debug for AuthResolveResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AuthResolveResponse")
            .field("headers", &REDACTED_CONFIG_VALUE)
            .field("query_params", &REDACTED_CONFIG_VALUE)
            .field(
                "endpoint_override",
                &self
                    .endpoint_override
                    .as_ref()
                    .map(|_| REDACTED_CONFIG_VALUE),
            )
            .field("expires_at_ms", &self.expires_at_ms)
            .field("principal_fingerprint", &self.principal_fingerprint)
            .field("updated_credential_payload", &REDACTED_CONFIG_VALUE)
            .field("updated_summary", &self.updated_summary)
            .finish()
    }
}

/// Request to cryptographically sign an outbound HTTP request (e.g., AWS SigV4).
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthSignRequest {
    pub method_id: AuthMethodId,
    #[schemars(with = "BTreeMap<String, BoundedAuthJson>")]
    pub config: BTreeMap<String, Value>,
    #[schemars(with = "Option<BoundedAuthJson>")]
    pub credential_payload: Option<Value>,
    pub method: String,
    pub url: String,
    pub headers: BTreeMap<String, String>,
    pub body_sha256: String,
    pub force_refresh: bool,
}

impl fmt::Debug for AuthSignRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AuthSignRequest")
            .field("method_id", &self.method_id)
            .field("config", &REDACTED_CONFIG_VALUE)
            .field("credential_payload", &REDACTED_CONFIG_VALUE)
            .field("method", &self.method)
            .field("url", &REDACTED_CONFIG_VALUE)
            .field("headers", &REDACTED_CONFIG_VALUE)
            .field("body_sha256", &self.body_sha256)
            .field("force_refresh", &self.force_refresh)
            .finish()
    }
}

/// Header mutations produced by signing an outbound HTTP request.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthSignResponse {
    pub set_headers: BTreeMap<String, String>,
    pub remove_headers: Vec<String>,
    pub principal_fingerprint: String,
    #[schemars(with = "Option<BoundedAuthJson>")]
    pub updated_credential_payload: Option<Value>,
    pub updated_summary: Option<CredentialSummary>,
}

impl fmt::Debug for AuthSignResponse {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AuthSignResponse")
            .field("set_headers", &REDACTED_CONFIG_VALUE)
            .field("remove_headers", &self.remove_headers)
            .field("principal_fingerprint", &self.principal_fingerprint)
            .field("updated_credential_payload", &REDACTED_CONFIG_VALUE)
            .field("updated_summary", &self.updated_summary)
            .finish()
    }
}

/// Request asking an auth plugin to discover available models for a route.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthDiscoverModelsRequest {
    pub method_id: AuthMethodId,
    #[schemars(with = "BTreeMap<String, BoundedAuthJson>")]
    pub config: BTreeMap<String, Value>,
    #[schemars(with = "Option<BoundedAuthJson>")]
    pub credential_payload: Option<Value>,
    pub protocol: String,
    pub base_url: Option<String>,
}

impl fmt::Debug for AuthDiscoverModelsRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AuthDiscoverModelsRequest")
            .field("method_id", &self.method_id)
            .field("protocol", &self.protocol)
            .finish_non_exhaustive()
    }
}

/// Models discovered by an auth plugin for a provider route.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthDiscoverModelsResponse {
    #[schemars(with = "Vec<BoundedAuthObject>")]
    pub models: Vec<Model>,
}

/// Request asking an auth plugin to revoke a stored credential remotely.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthRevokeRequest {
    pub method_id: AuthMethodId,
    #[schemars(with = "BTreeMap<String, BoundedAuthJson>")]
    pub config: BTreeMap<String, Value>,
    #[schemars(with = "BoundedAuthJson")]
    pub credential_payload: Value,
}

impl fmt::Debug for AuthRevokeRequest {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AuthRevokeRequest")
            .field("method_id", &self.method_id)
            .finish_non_exhaustive()
    }
}

/// Result of attempting to revoke a stored credential remotely.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct AuthRevokeResponse {
    pub revoked: bool,
}

// The service contract compiler requires the bounded JSON marker for opaque
// plugin data and for shared wire types that have no JsonSchema implementation.
struct BoundedAuthJson;

impl JsonSchema for BoundedAuthJson {
    fn schema_name() -> Cow<'static, str> {
        "BoundedAuthJson".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json!({
            "x-agena-json-escape": true,
            "x-agena-json-max-bytes": MAX_JSON_ESCAPE_BYTES,
            "x-agena-json-max-depth": MAX_JSON_ESCAPE_DEPTH,
        })
        .try_into()
        .expect("bounded auth JSON schema is an object")
    }
}

struct BoundedAuthObject;

impl JsonSchema for BoundedAuthObject {
    fn schema_name() -> Cow<'static, str> {
        "BoundedAuthObject".into()
    }

    fn json_schema(generator: &mut SchemaGenerator) -> Schema {
        let mut schema = BoundedAuthJson::json_schema(generator);
        schema.insert("type".into(), json!("object"));
        schema
    }
}

/// Placeholder string substituted for sensitive values in redacted configs and
/// `Debug` output.
pub const REDACTED_CONFIG_VALUE: &str = "[REDACTED]";

fn normalize_auth_config_key(key: &str) -> String {
    let key = key.trim();
    let mut normalized = String::with_capacity(key.len());
    let mut chars = key.chars().peekable();
    let mut previous = '_';

    while let Some(ch) = chars.next() {
        let separator = matches!(ch, '-' | '.' | '_') || ch.is_whitespace();
        let word_boundary = ch.is_ascii_uppercase()
            && (previous.is_ascii_lowercase()
                || previous.is_ascii_digit()
                || (previous.is_ascii_uppercase()
                    && chars.peek().is_some_and(char::is_ascii_lowercase)));

        if (separator || word_boundary) && !normalized.is_empty() && !normalized.ends_with('_') {
            normalized.push('_');
        }
        if !separator {
            normalized.push(ch.to_ascii_lowercase());
        }
        previous = ch;
    }

    if normalized.ends_with('_') {
        normalized.pop();
    }
    normalized
}

/// Returns `true` if `key` matches a known sensitive credential or flow-state
/// field name across snake_case, kebab-case, camelCase, and acronym spellings.
pub fn is_sensitive_auth_config_key(key: &str) -> bool {
    matches!(
        normalize_auth_config_key(key).as_str(),
        "inline_api_key"
            | "api_key"
            | "access_key_id"
            | "secret_access_key"
            | "session_token"
            | "access_token"
            | "refresh_token"
            | "id_token"
            | "client_secret"
            | "clientsecret"
            | "password"
            | "secret"
            | "token"
            | "private_key"
            | "authorization"
            | "authorization_code"
            | "bearer_token"
            | "oauth_token"
            | "device_code"
            | "code_verifier"
            | "pkce"
            | "pkce_verifier"
            | "pkce_state"
            | "flow_state"
            | "credential_payload"
    )
}

/// Returns a deep copy of `map` with all sensitive keys replaced by
/// `REDACTED_CONFIG_VALUE`.
pub fn redact_auth_config_map(map: &BTreeMap<String, Value>) -> BTreeMap<String, Value> {
    fn redact_value(value: &mut Value) {
        match value {
            Value::Object(entries) => {
                for (key, value) in entries {
                    redact_entry(key, value);
                }
            }
            Value::Array(entries) => entries.iter_mut().for_each(redact_value),
            _ => {}
        }
    }

    fn redact_entry(key: &str, value: &mut Value) {
        if is_sensitive_auth_config_key(key) {
            *value = Value::String(REDACTED_CONFIG_VALUE.to_owned());
        } else {
            redact_value(value);
        }
    }

    let mut redacted = map.clone();
    for (key, value) in &mut redacted {
        redact_entry(key, value);
    }
    redacted
}

pub(crate) mod public_auth_config {
    use super::*;
    use serde::{Deserializer, Serializer, de, ser};

    pub(crate) const SECRET_CONFIG_MESSAGE: &str =
        "auth config contains credential material or private flow state";

    pub(crate) fn contains_secrets(config: &BTreeMap<String, Value>) -> bool {
        fn entry_has_secret(key: &str, value: &Value) -> bool {
            (is_sensitive_auth_config_key(key)
                && !value.is_null()
                && value.as_str() != Some(REDACTED_CONFIG_VALUE))
                || value_has_secret(value)
        }

        fn value_has_secret(value: &Value) -> bool {
            match value {
                Value::Object(entries) => entries
                    .iter()
                    .any(|(key, value)| entry_has_secret(key, value)),
                Value::Array(entries) => entries.iter().any(value_has_secret),
                _ => false,
            }
        }

        config
            .iter()
            .any(|(key, value)| entry_has_secret(key, value))
    }

    pub(crate) fn serialize<S: Serializer>(
        config: &BTreeMap<String, Value>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        if contains_secrets(config) {
            return Err(ser::Error::custom(SECRET_CONFIG_MESSAGE));
        }
        config.serialize(serializer)
    }

    pub(crate) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<BTreeMap<String, Value>, D::Error> {
        let config = BTreeMap::deserialize(deserializer)?;
        if contains_secrets(&config) {
            return Err(de::Error::custom(SECRET_CONFIG_MESSAGE));
        }
        Ok(config)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProviderDraftAuth;

    #[test]
    fn normalizes_auth_config_key_boundaries_and_separators() {
        for (key, expected) in [
            (" \t__API.\u{0085}__Key-- ", "api_key"),
            ("API Key", "api_key"),
            ("oauth2APIToken", "oauth2_api_token"),
            (" __-\t. ", ""),
        ] {
            assert_eq!(normalize_auth_config_key(key), expected, "{key:?}");
        }
    }

    #[test]
    fn identifies_sensitive_auth_config_keys_across_spellings() {
        for key in [
            "api_key",
            "api-key",
            "apiKey",
            "ApiKey",
            "APIKey",
            "API_KEY",
            "accessToken",
            "refreshToken",
            "idToken",
            "IDToken",
            "clientSecret",
            "clientsecret",
            "credentialPayload",
            "flowState",
            "pkceVerifier",
            "PKCEVerifier",
            "secretAccessKey",
            "accessKeyId",
            "AccessKeyID",
            "sessionToken",
            "privateKey",
            "authorizationCode",
            "bearerToken",
            "oauthToken",
            "deviceCode",
            "codeVerifier",
            "inlineApiKey",
            "pkceState",
            "secret",
        ] {
            assert!(is_sensitive_auth_config_key(key), "{key:?}");
        }

        for key in [
            "env_var",
            "apiKeyEnv",
            "APIKeyEnv",
            "region",
            "instanceUrl",
            "client_id",
            "clientId",
            "profile",
            "enterprise_domain",
        ] {
            assert!(!is_sensitive_auth_config_key(key), "{key:?}");
        }
    }

    #[test]
    fn redacts_nested_auth_config_keys_across_spellings() {
        let config = serde_json::from_value(json!({
            "apiKey": "private-key",
            "APIKey": "private-acronym-key",
            "apiKeyEnv": "PROVIDER_API_KEY",
            "options": {
                "accessToken": "private-token",
                "region": "west",
                "profiles": [{"IDToken": "private-id", "clientId": "public-client"}]
            }
        }))
        .unwrap();

        assert_eq!(
            serde_json::to_value(redact_auth_config_map(&config)).unwrap(),
            json!({
                "apiKey": REDACTED_CONFIG_VALUE,
                "APIKey": REDACTED_CONFIG_VALUE,
                "apiKeyEnv": "PROVIDER_API_KEY",
                "options": {
                    "accessToken": REDACTED_CONFIG_VALUE,
                    "region": "west",
                    "profiles": [{"IDToken": REDACTED_CONFIG_VALUE, "clientId": "public-client"}]
                }
            })
        );
    }

    #[test]
    fn provider_draft_auth_rejects_camel_case_and_acronym_secrets() {
        let wire = json!({
            "method": "core.none",
            "config": {"apiKeyEnv": "PROVIDER_API_KEY", "region": "west"}
        });
        let draft: ProviderDraftAuth = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(
            serde_json::to_value(&draft).unwrap()["config"],
            wire["config"]
        );

        for (key, value) in [
            ("apiKey", json!("private-key")),
            ("APIKey", json!("private-acronym-key")),
            ("options", json!([{"PKCEVerifier": "private-verifier"}])),
        ] {
            let mut wire = wire.clone();
            wire["config"][key] = value.clone();
            let mut draft = draft.clone();
            draft.config.insert(key.to_owned(), value);

            for error in [
                serde_json::to_value(draft).unwrap_err(),
                serde_json::from_value::<ProviderDraftAuth>(wire).unwrap_err(),
            ] {
                assert_eq!(
                    error.to_string(),
                    public_auth_config::SECRET_CONFIG_MESSAGE,
                    "{key:?}"
                );
            }
        }
    }

    #[test]
    fn public_flow_steps_discard_plugin_state_and_vault_payloads() {
        let browser_step = AuthFlowStep::OpenBrowser {
            flow_state: json!({"pkce_verifier": "private-verifier"}),
            authorize_url: "https://login.example/authorize".to_owned(),
            state: "public-callback-state".to_owned(),
            callback_mode: OAuthCallbackMode::Loopback,
            callback_port_hint: Some(1455),
            instructions: None,
        };
        assert!(!format!("{browser_step:?}").contains("private-verifier"));
        let public_step = serde_json::to_value(browser_step.into_public(None).unwrap()).unwrap();
        assert_eq!(public_step["state"], "public-callback-state");
        assert!(public_step.get("flow_state").is_none());

        let complete = AuthFlowStep::Completed {
            credential_payload: json!({"access_token": "private-token"}),
            summary: CredentialSummary {
                kind_label: "OAuth account".to_owned(),
                account_label: Some("Test account".to_owned()),
                account_id: None,
                enterprise_host: None,
                expires_at_ms: None,
                detail: None,
            },
            principal_fingerprint: "private-principal".to_owned(),
        };
        assert!(complete.clone().into_public(None).is_none());
        let credential_id: CredentialId = "cred_saved".parse().unwrap();
        let completed_step = complete.into_public(Some(credential_id)).unwrap();
        let wire = serde_json::to_value(completed_step).unwrap();
        assert_eq!(wire["credential_id"], "cred_saved");
        assert_eq!(wire["summary"]["account_label"], "Test account");
        assert!(wire.get("credential_payload").is_none());
        assert!(wire.get("principal_fingerprint").is_none());
    }

    #[test]
    fn signing_and_resolution_debug_omit_secret_values() {
        let resolve: AuthResolveResponse = serde_json::from_value(json!({
            "headers": {"Authorization": "secret-header"},
            "query_params": {"api_key": "secret-query"},
            "principal_fingerprint": "principal",
            "updated_credential_payload": "secret-payload"
        }))
        .unwrap();
        let sign: AuthSignRequest = serde_json::from_value(json!({
            "method_id": "acme.sign",
            "config": {"custom": "secret-config"},
            "credential_payload": "secret-creds",
            "method": "POST",
            "url": "https://api.example?key=secret-url",
            "headers": {"Authorization": "secret-header"},
            "body_sha256": "digest",
            "force_refresh": false
        }))
        .unwrap();
        let signed: AuthSignResponse = serde_json::from_value(json!({
            "set_headers": {"Authorization": "secret-signature"},
            "remove_headers": [],
            "principal_fingerprint": "principal",
            "updated_credential_payload": "secret-new"
        }))
        .unwrap();
        for debug in [
            format!("{resolve:?}"),
            format!("{sign:?}"),
            format!("{signed:?}"),
        ] {
            assert!(!debug.contains("secret-"));
            assert!(debug.contains(REDACTED_CONFIG_VALUE));
        }
        assert_eq!(
            serde_json::to_value(&resolve).unwrap()["headers"]["Authorization"],
            "secret-header"
        );
    }
}
