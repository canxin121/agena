//! Built-in implementations of the provider auth ABI.

pub(crate) mod aws_sigv4;
mod cline;
mod core_api_key;
mod core_none;
pub(crate) mod github_copilot;
pub(crate) mod gitlab_duo;
mod google_adc;
mod openai_chatgpt;
mod sap_ai_core;

use std::{collections::BTreeMap, sync::Arc, time::SystemTime};

use agena_plugin_contracts::{SettingsContract, SettingsNode, SettingsNodeKind};
use agena_provider::{
    AuthFlowContinueRequest, AuthFlowDescriptor, AuthFlowKind, AuthFlowStep, AuthMethodDescriptor,
    AuthMethodId, AuthResolveResponse, CredentialSummary, DeviceCodeStart, OAuthAuthorizeStart,
    OAuthCallbackMode, OAuthTokenResponse, ProviderErrorKind,
};
use agena_runtime_config::ConfigEnvironment;
use agena_runtime_provider::{AuthMethodRegistry, ProviderAuthMethod};
use serde_json::Value;
use sha2::{Digest, Sha256};

use crate::ProviderError;

type Values = BTreeMap<String, Value>;

const STANDARD_HTTP: &[&str] = &[
    "ollama",
    "openai_responses",
    "openai_chat_completions",
    "anthropic",
    "gemini",
    "gemini_interactions",
];
const BROWSER_FLOW: &str = "oauth_browser";
const DEVICE_FLOW: &str = "oauth_device";

/// Register the first-party methods alongside any plugin-contributed methods.
pub fn register_builtin_auth_methods(
    registry: &mut AuthMethodRegistry,
    http: reqwest::Client,
    env: Arc<dyn ConfigEnvironment>,
) -> Result<(), ProviderError> {
    let methods: [Arc<dyn ProviderAuthMethod>; 9] = [
        Arc::new(core_none::NoneAuth::new()),
        Arc::new(core_api_key::ApiKeyAuth::new(env.clone())),
        Arc::new(cline::ClineAuth::new(env.clone())),
        Arc::new(openai_chatgpt::ChatGptAuth::new()),
        Arc::new(github_copilot::CopilotAuth::new()),
        Arc::new(gitlab_duo::GitlabAuth::new(env.clone())),
        Arc::new(aws_sigv4::AwsAuth::new(env.clone())),
        Arc::new(google_adc::GoogleAdcAuth::new()),
        Arc::new(sap_ai_core::SapAuth::new(http, env)),
    ];
    for method in &methods {
        let descriptor = method.descriptor();
        if registry.get(&descriptor.id).is_some() {
            return Err(ProviderError::Config(format!(
                "auth method {} is already registered",
                descriptor.id
            )));
        }
        for schema in std::iter::once(&descriptor.config_schema).chain(
            descriptor
                .login_flows
                .iter()
                .filter_map(|flow| flow.input_schema.as_ref()),
        ) {
            schema.validate().map_err(|error| {
                ProviderError::Config(format!(
                    "invalid auth schema for {}: {error}",
                    descriptor.id
                ))
            })?;
        }
    }
    for method in methods {
        registry.register(method)?;
    }
    Ok(())
}

pub(crate) fn static_api_key(
    vault: Arc<agena_runtime_provider::CredentialVault>,
    env: Arc<dyn ConfigEnvironment>,
    key: String,
) -> agena_runtime_provider::ManagedCredential {
    agena_runtime_provider::ManagedCredential::new(
        Arc::new(core_api_key::ApiKeyAuth::new(env)),
        vault,
        None,
        BTreeMap::from([("inline_api_key".into(), Value::String(key))]),
        None,
    )
}

fn descriptor(
    id: AuthMethodId,
    name: &str,
    description: &str,
    protocols: &[&str],
) -> AuthMethodDescriptor {
    AuthMethodDescriptor {
        id,
        display_name: name.into(),
        description: description.into(),
        owner_plugin: None,
        requires_credential: false,
        config_schema: SettingsContract::empty_object(name, description),
        login_flows: Vec::new(),
        compatible_protocols: protocols.iter().map(|value| (*value).into()).collect(),
        supports_request_signing: false,
        supports_model_discovery: false,
        supports_refresh: false,
        dialect: None,
        allowed_auth_origins: Vec::new(),
        allowed_endpoint_hosts: Vec::new(),
    }
}

fn settings(title: &str, fields: Vec<SettingsNode>) -> SettingsContract {
    let mut root = SettingsNode::root_object(title, "");
    root.default = None;
    root.kind = SettingsNodeKind::Object { fields };
    SettingsContract::new(root)
}

fn field(id: &str, title: &str, kind: SettingsNodeKind) -> SettingsNode {
    SettingsNode {
        id: id.into(),
        path: format!("/{id}"),
        title: title.into(),
        description: String::new(),
        required: false,
        default: None,
        constraints: Default::default(),
        sensitive: false,
        secret: false,
        kind,
    }
}

fn text_field(id: &str, title: &str) -> SettingsNode {
    field(id, title, SettingsNodeKind::Text)
}

fn secret_field(id: &str, title: &str, required: bool) -> SettingsNode {
    let mut field = text_field(id, title);
    field.sensitive = true;
    field.required = required;
    field
}

fn default_field(id: &str, title: &str, default: &str) -> SettingsNode {
    let mut field = text_field(id, title);
    field.default = Some(Value::String(default.into()));
    field
}

fn flow(
    id: &str,
    label: &str,
    kind: AuthFlowKind,
    schema: Option<SettingsContract>,
) -> AuthFlowDescriptor {
    AuthFlowDescriptor {
        id: id.into(),
        label: label.into(),
        description: None,
        kind,
        input_schema: schema,
    }
}

fn unsupported_flow() -> ProviderError {
    ProviderError::Config("unsupported provider auth flow".into())
}

fn start_form(
    descriptor: &AuthMethodDescriptor,
    id: &str,
    values: &Values,
) -> Result<Option<AuthFlowStep>, ProviderError> {
    let flow = descriptor
        .login_flows
        .iter()
        .find(|flow| flow.id == id)
        .ok_or_else(unsupported_flow)?;
    let schema = flow.input_schema.as_ref().ok_or_else(unsupported_flow)?;
    if values.is_empty() {
        return Ok(Some(AuthFlowStep::PromptForm {
            flow_state: Value::Null,
            title: flow.label.clone(),
            description: flow.description.clone(),
            schema: schema.clone(),
        }));
    }
    schema
        .validate_value(&serde_json::to_value(values)?)
        .map_err(|error| ProviderError::Config(format!("invalid auth form input: {error}")))?;
    Ok(None)
}

fn str_value(value: Option<&Value>) -> Option<&str> {
    value
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn text<'a>(values: &'a Values, name: &str) -> Option<&'a str> {
    str_value(values.get(name))
}

fn payload_text<'a>(payload: Option<&'a Value>, name: &str) -> Option<&'a str> {
    str_value(payload.and_then(|payload| payload.get(name)))
}

fn required_text<'a>(values: &'a Values, name: &str) -> Result<&'a str, ProviderError> {
    text(values, name).ok_or_else(|| ProviderError::Config(format!("{name} is required")))
}

fn env_value(env: &dyn ConfigEnvironment, name: &str) -> Option<String> {
    env.var(name)
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn fingerprint(namespace: &str, principal: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(namespace.as_bytes());
    digest.update([0]);
    digest.update(principal.as_bytes());
    hex::encode(digest.finalize())
}

fn resolved(principal_fingerprint: String) -> AuthResolveResponse {
    AuthResolveResponse {
        headers: BTreeMap::new(),
        query_params: BTreeMap::new(),
        endpoint_override: None,
        expires_at_ms: None,
        principal_fingerprint,
        updated_credential_payload: None,
        updated_summary: None,
    }
}

fn bearer(token: &str, principal_fingerprint: String) -> AuthResolveResponse {
    let mut response = resolved(principal_fingerprint);
    response
        .headers
        .insert("authorization".into(), format!("Bearer {token}"));
    response
}

fn summary(kind: &str) -> CredentialSummary {
    CredentialSummary {
        kind_label: kind.into(),
        account_label: None,
        account_id: None,
        enterprise_host: None,
        expires_at_ms: None,
        detail: None,
    }
}

fn oauth_summary(kind: &str, token: &OAuthTokenResponse) -> CredentialSummary {
    CredentialSummary {
        account_id: token
            .account_id
            .clone()
            .or_else(|| token.user.as_ref().map(|user| user.id.clone())),
        account_label: token.user.as_ref().map(|user| {
            user.email
                .clone()
                .or_else(|| user.name.clone())
                .unwrap_or_else(|| user.username.clone())
        }),
        expires_at_ms: token_expiry(token.expires_at_ms),
        ..summary(kind)
    }
}

fn token_expiry(ms: i64) -> Option<i64> {
    (ms > 0).then_some(ms)
}

fn system_expiry(time: SystemTime) -> Option<i64> {
    i64::try_from(
        time.duration_since(SystemTime::UNIX_EPOCH)
            .ok()?
            .as_millis(),
    )
    .ok()
}

fn should_refresh(force: bool, expires_at_ms: i64) -> bool {
    force || expires_at_ms > 0 && expires_at_ms <= chrono::Utc::now().timestamp_millis() + 60_000
}

fn auth_error(provider: &str, message: &str) -> ProviderError {
    ProviderError::classified(provider, ProviderErrorKind::Authentication, message, false)
}

fn browser_step(start: OAuthAuthorizeStart, redirect_uri: &str, mut state: Value) -> AuthFlowStep {
    state["state"] = Value::String(start.state.clone());
    state["pkce_verifier"] = Value::String(start.pkce_verifier);
    state["redirect_uri"] = Value::String(redirect_uri.into());
    AuthFlowStep::OpenBrowser {
        flow_state: state,
        authorize_url: start.authorize_url,
        state: start.state,
        callback_mode: OAuthCallbackMode::Loopback,
        callback_port_hint: url::Url::parse(redirect_uri)
            .ok()
            .and_then(|url| url.port()),
        instructions: None,
    }
}

/// Verify state for both presenter-delivered callbacks and pasted URLs.
fn browser_code(req: &AuthFlowContinueRequest) -> Result<String, ProviderError> {
    let invalid = || ProviderError::Config("invalid or mismatched OAuth callback".into());
    let (code, state) = if let Some(raw) = req.callback_url.as_deref() {
        let callback = url::Url::parse(raw).map_err(|_| invalid())?;
        let expected =
            url::Url::parse(flow_text(&req.flow_state, "redirect_uri")?).map_err(|_| invalid())?;
        if !agena_runtime_provider::provider::utils::same_provider_origin(&callback, &expected)
            || callback.path() != expected.path()
            || !callback.username().is_empty()
            || callback.password().is_some()
        {
            return Err(invalid());
        }
        let mut query = callback.query_pairs();
        let code = query
            .find(|(name, _)| name == "code")
            .map(|(_, value)| value.into_owned());
        let state = callback
            .query_pairs()
            .find(|(name, _)| name == "state")
            .map(|(_, value)| value.into_owned());
        (code, state)
    } else {
        (req.code.clone(), req.state.clone())
    };
    if state.as_deref() != Some(flow_text(&req.flow_state, "state")?) {
        return Err(invalid());
    }
    code.filter(|code| !code.trim().is_empty())
        .ok_or_else(invalid)
}

fn flow_text<'a>(state: &'a Value, name: &str) -> Result<&'a str, ProviderError> {
    payload_text(Some(state), name)
        .ok_or_else(|| ProviderError::Config("invalid or expired OAuth flow state".into()))
}

fn device_step(start: DeviceCodeStart, mut state: Value) -> AuthFlowStep {
    let interval = start.interval_seconds.max(1);
    state["device_code"] = Value::String(start.device_code);
    state["user_code"] = Value::String(start.user_code.clone());
    state["interval_secs"] = Value::from(interval);
    AuthFlowStep::ShowDeviceCode {
        flow_state: state,
        verification_uri: start.verification_url,
        verification_uri_complete: None,
        user_code: start.user_code,
        interval_secs: interval,
        expires_in_secs: 15 * 60,
    }
}

fn pending_device(state: Value) -> AuthFlowStep {
    AuthFlowStep::Pending {
        interval_secs: state["interval_secs"].as_u64(),
        flow_state: state,
        message: None,
    }
}

#[cfg(test)]
mod tests;
