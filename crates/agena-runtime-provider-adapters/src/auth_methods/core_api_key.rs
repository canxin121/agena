use std::sync::Arc;

use agena_provider::{
    AuthFlowContinueRequest, AuthFlowKind, AuthFlowStartRequest, AuthFlowStep,
    AuthMethodDescriptor, AuthMethodId, AuthResolveRequest, AuthResolveResponse,
};
use agena_runtime_config::ConfigEnvironment;
use agena_runtime_provider::ProviderAuthMethod;
use async_trait::async_trait;
use serde_json::json;

use super::{
    STANDARD_HTTP, Values, auth_error, bearer, descriptor, env_value, fingerprint, flow,
    payload_text, required_text, secret_field, settings, start_form, summary, text, text_field,
    unsupported_flow,
};
use crate::ProviderError;

const API_KEY: &str = "api_key";

pub(super) struct ApiKeyAuth {
    descriptor: AuthMethodDescriptor,
    env: Arc<dyn ConfigEnvironment>,
}

impl ApiKeyAuth {
    pub(super) fn new(env: Arc<dyn ConfigEnvironment>) -> Self {
        Self::with_descriptor(
            env,
            descriptor(
                AuthMethodId::core_api_key(),
                "API Key",
                "Use a saved API key or an environment variable.",
                STANDARD_HTTP,
            ),
        )
    }

    pub(super) fn with_descriptor(
        env: Arc<dyn ConfigEnvironment>,
        mut descriptor: AuthMethodDescriptor,
    ) -> Self {
        descriptor.config_schema = settings(
            "API key settings",
            vec![
                text_field("env_var", "Environment variable"),
                secret_field(
                    "inline_api_key",
                    "Inline API key (headless configuration)",
                    false,
                ),
            ],
        );
        descriptor.login_flows = vec![flow(
            API_KEY,
            "API Key",
            AuthFlowKind::Form,
            Some(settings(
                "API Key",
                vec![secret_field(API_KEY, "API key", true)],
            )),
        )];
        Self { descriptor, env }
    }

    fn submit(&self, id: &str, values: &Values) -> Result<AuthFlowStep, ProviderError> {
        if id != API_KEY {
            return Err(unsupported_flow());
        }
        if let Some(prompt) = start_form(&self.descriptor, id, values)? {
            return Ok(prompt);
        }
        let raw = required_text(values, API_KEY)?;
        let key = normalize_api_key(raw)
            .ok_or_else(|| ProviderError::Config(format!("{API_KEY} is required")))?;
        Ok(AuthFlowStep::Completed {
            credential_payload: json!({API_KEY: key}),
            summary: summary("API Key"),
            principal_fingerprint: fingerprint(self.descriptor.id.as_ref(), key),
        })
    }
}

pub(crate) fn normalize_api_key(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let value = trimmed
        .get(..6)
        .filter(|prefix| prefix.eq_ignore_ascii_case("bearer"))
        .and_then(|_| trimmed.get(6..))
        .filter(|rest| rest.starts_with(char::is_whitespace))
        .map_or(trimmed, str::trim);
    (!value.is_empty() && value != agena_provider::REDACTED_CONFIG_VALUE).then_some(value)
}

#[async_trait]
impl ProviderAuthMethod for ApiKeyAuth {
    fn descriptor(&self) -> &AuthMethodDescriptor {
        &self.descriptor
    }

    fn static_principal_fingerprint(&self, config: &Values) -> Option<String> {
        let key = text(config, "env_var")
            .and_then(|name| env_value(self.env.as_ref(), name))
            .and_then(|value| normalize_api_key(&value).map(str::to_owned))
            .or_else(|| {
                text(config, "inline_api_key")
                    .and_then(normalize_api_key)
                    .map(str::to_owned)
            })?;
        Some(fingerprint(self.descriptor.id.as_ref(), &key))
    }

    async fn flow_start(&self, req: AuthFlowStartRequest) -> Result<AuthFlowStep, ProviderError> {
        self.submit(&req.flow_id, &req.form_values)
    }

    async fn flow_continue(
        &self,
        req: AuthFlowContinueRequest,
    ) -> Result<AuthFlowStep, ProviderError> {
        self.submit(&req.flow_id, &req.form_values)
    }

    async fn resolve(&self, req: AuthResolveRequest) -> Result<AuthResolveResponse, ProviderError> {
        let key = payload_text(req.credential_payload.as_ref(), API_KEY)
            .and_then(normalize_api_key)
            .map(str::to_owned)
            .or_else(|| {
                text(&req.config, "env_var")
                    .and_then(|name| env_value(self.env.as_ref(), name))
                    .and_then(|value| normalize_api_key(&value).map(str::to_owned))
            })
            .or_else(|| {
                text(&req.config, "inline_api_key")
                    .and_then(normalize_api_key)
                    .map(str::to_owned)
            })
            .ok_or_else(|| auth_error(self.descriptor.id.as_ref(), "API key is unavailable"))?;
        Ok(bearer(&key, fingerprint(self.descriptor.id.as_ref(), &key)))
    }
}

#[cfg(test)]
mod tests {
    use super::normalize_api_key;

    #[test]
    fn normalize_api_key_trims_strips_bearer_prefix_and_rejects_redacted() {
        assert_eq!(normalize_api_key("  sk-test-123  "), Some("sk-test-123"));
        assert_eq!(
            normalize_api_key("  Bearer   sk-test-123  "),
            Some("sk-test-123")
        );
        assert_eq!(
            normalize_api_key("bearer\tsk-test-123"),
            Some("sk-test-123")
        );
        assert_eq!(
            normalize_api_key("bearersk-not-a-prefix"),
            Some("bearersk-not-a-prefix")
        );
        assert_eq!(normalize_api_key("   "), None);
        assert_eq!(normalize_api_key("Bearer   "), None);
        assert_eq!(
            normalize_api_key(agena_provider::REDACTED_CONFIG_VALUE),
            None
        );
    }
}
