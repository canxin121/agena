use agena_provider::{
    AdapterDialectPatch, AnthropicDialectProfile, AuthFlowContinueRequest, AuthFlowKind,
    AuthFlowStartRequest, AuthFlowStep, AuthMethodDescriptor, AuthMethodId, AuthResolveRequest,
    AuthResolveResponse, DialectRequestRules, ModelListFormat, OpenAiDialectProfile,
    ProviderCapabilityFamilyConfig,
};
use agena_runtime_provider::{
    ProviderAuthMethod,
    provider::auth::oauth::{poll_copilot_device_code, start_copilot_device_code},
};
use async_trait::async_trait;
use serde_json::json;

use super::{
    DEVICE_FLOW, auth_error, bearer, descriptor, device_step, fingerprint, flow, flow_text,
    oauth_summary, payload_text, pending_device, settings, text, text_field, unsupported_flow,
};
use crate::ProviderError;

const ID: &str = agena_provider::BUILTIN_GITHUB_COPILOT;
const PUBLIC_DOMAIN: &str = "github.com";

pub(super) struct CopilotAuth(AuthMethodDescriptor);

impl CopilotAuth {
    pub(super) fn new() -> Self {
        let mut descriptor = descriptor(
            AuthMethodId::builtin_github_copilot(),
            "GitHub Copilot",
            "Sign in using a device code for GitHub.com or a GitHub Enterprise domain.",
            &["openai_responses", "openai_chat_completions", "anthropic"],
        );
        descriptor.requires_credential = true;
        descriptor.login_flows = vec![flow(
            DEVICE_FLOW,
            "GitHub Copilot Device Code",
            AuthFlowKind::OAuthDevice,
            Some(settings(
                "GitHub Copilot",
                vec![text_field("enterprise_domain", "Enterprise domain")],
            )),
        )];
        descriptor.allowed_auth_origins = vec!["https://github.com".into()];
        descriptor.allowed_endpoint_hosts =
            vec!["api.githubcopilot.com".into(), "copilot-api.*".into()];
        descriptor.dialect = Some(AdapterDialectPatch {
            default_base_url: Some("https://api.githubcopilot.com".into()),
            openai_profile: Some(OpenAiDialectProfile::GithubCopilot),
            anthropic_profile: Some(AnthropicDialectProfile::GithubCopilot),
            capability_family: Some(ProviderCapabilityFamilyConfig::OpenAi),
            request_rules: DialectRequestRules {
                model_list_format: Some(ModelListFormat::CopilotFiltered),
                ..Default::default()
            },
            ..Default::default()
        });
        Self(descriptor)
    }
}

fn domain(raw: &str) -> Result<String, ProviderError> {
    let invalid =
        || ProviderError::Config("GitHub Enterprise requires a valid HTTPS domain".into());
    let raw = raw
        .strip_prefix("https://")
        .unwrap_or(raw)
        .trim_end_matches('/');
    let url = url::Url::parse(&format!("https://{raw}")).map_err(|_| invalid())?;
    if !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
        || url.path() != "/"
        || url.query().is_some()
        || url.fragment().is_some()
        || raw.contains(['@', ':', '/', '\\', '%'])
    {
        return Err(invalid());
    }
    let host = url.domain().ok_or_else(invalid)?;
    let valid = host.contains('.')
        && host.split('.').all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && !label.starts_with('-')
                && !label.ends_with('-')
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        });
    if !valid {
        return Err(invalid());
    }
    Ok(host.to_owned())
}

pub(crate) fn enterprise_endpoint(
    payload: &serde_json::Value,
) -> Result<Option<String>, ProviderError> {
    Ok(payload_text(Some(payload), "enterprise_domain")
        .map(domain)
        .transpose()?
        .filter(|host| host != PUBLIC_DOMAIN)
        .map(|domain| format!("https://copilot-api.{domain}")))
}

fn principal(token: &str, host: &str) -> String {
    fingerprint(ID, &format!("{host}\0{token}"))
}

#[async_trait]
impl ProviderAuthMethod for CopilotAuth {
    fn descriptor(&self) -> &AuthMethodDescriptor {
        &self.0
    }

    async fn flow_start(&self, req: AuthFlowStartRequest) -> Result<AuthFlowStep, ProviderError> {
        if req.flow_id != DEVICE_FLOW {
            return Err(unsupported_flow());
        }
        let host = domain(text(&req.form_values, "enterprise_domain").unwrap_or(PUBLIC_DOMAIN))?;
        let start = start_copilot_device_code(&host).await?;
        Ok(device_step(start, json!({"domain": host})))
    }

    async fn flow_continue(
        &self,
        req: AuthFlowContinueRequest,
    ) -> Result<AuthFlowStep, ProviderError> {
        if req.flow_id != DEVICE_FLOW {
            return Err(unsupported_flow());
        }
        let host = flow_text(&req.flow_state, "domain")?;
        let Some(token) =
            poll_copilot_device_code(host, flow_text(&req.flow_state, "device_code")?).await?
        else {
            return Ok(pending_device(req.flow_state));
        };
        let enterprise = (host != PUBLIC_DOMAIN).then_some(host);
        let mut summary = oauth_summary("GitHub Copilot OAuth", &token);
        summary.enterprise_host = enterprise.map(str::to_owned);
        Ok(AuthFlowStep::Completed {
            credential_payload: json!({"access_token": token.access, "enterprise_domain": enterprise}),
            summary,
            principal_fingerprint: principal(&token.access, host),
        })
    }

    async fn resolve(&self, req: AuthResolveRequest) -> Result<AuthResolveResponse, ProviderError> {
        let payload = req.credential_payload.as_ref();
        let token = payload_text(payload, "access_token")
            .ok_or_else(|| auth_error(ID, "GitHub Copilot token is unavailable"))?;
        let host = payload_text(payload, "enterprise_domain")
            .map(domain)
            .transpose()?;
        let mut response = bearer(
            token,
            principal(token, host.as_deref().unwrap_or(PUBLIC_DOMAIN)),
        );
        response.endpoint_override = payload.map(enterprise_endpoint).transpose()?.flatten();
        Ok(response)
    }
}
