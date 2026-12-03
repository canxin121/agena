use agena_provider::{
    AdapterDialectPatch, AuthFlowContinueRequest, AuthFlowKind, AuthFlowStartRequest, AuthFlowStep,
    AuthMethodDescriptor, AuthMethodId, AuthResolveRequest, AuthResolveResponse,
    ProviderCapabilityFamilyConfig, ProviderErrorKind,
};
use agena_provider_google_auth::{GoogleAdcErrorKind, resolve_token};
use agena_runtime_provider::ProviderAuthMethod;
use async_trait::async_trait;
use serde_json::json;

use super::{bearer, descriptor, fingerprint, flow, summary, system_expiry, unsupported_flow};
use crate::ProviderError;

const ID: &str = agena_provider::BUILTIN_GOOGLE_ADC;
const PROBE: &str = "adc_probe";

pub(super) struct GoogleAdcAuth(AuthMethodDescriptor);

impl GoogleAdcAuth {
    pub(super) fn new() -> Self {
        let mut descriptor = descriptor(
            AuthMethodId::builtin_google_adc(),
            "Google Application Default Credentials",
            "Use the Google SDK default credentials for the Vertex AI OpenAI endpoint.",
            &["openai_chat_completions"],
        );
        descriptor.login_flows = vec![flow(
            PROBE,
            "Verify Google ADC",
            AuthFlowKind::ExternalProbe,
            None,
        )];
        descriptor.supports_refresh = true;
        descriptor.allowed_auth_origins = vec![
            "https://oauth2.googleapis.com".into(),
            "https://sts.googleapis.com".into(),
        ];
        descriptor.dialect = Some(AdapterDialectPatch {
            capability_family: Some(ProviderCapabilityFamilyConfig::Gemini),
            ..Default::default()
        });
        Self(descriptor)
    }
}

async fn resolve(force_refresh: bool) -> Result<AuthResolveResponse, ProviderError> {
    let token = resolve_token(force_refresh).await.map_err(|error| {
        let kind = match error.kind {
            GoogleAdcErrorKind::Configuration => ProviderErrorKind::Misconfiguration,
            GoogleAdcErrorKind::Authentication => ProviderErrorKind::Authentication,
            GoogleAdcErrorKind::Transient => ProviderErrorKind::Unavailable,
            GoogleAdcErrorKind::Other => ProviderErrorKind::Internal,
        };
        ProviderError::classified(ID, kind, error.to_string(), error.is_retryable())
    })?;
    let mut auth = bearer(&token.access_token, fingerprint(ID, &token.access_token));
    auth.expires_at_ms = token.expires_at.and_then(system_expiry);
    Ok(auth)
}

#[async_trait]
impl ProviderAuthMethod for GoogleAdcAuth {
    fn descriptor(&self) -> &AuthMethodDescriptor {
        &self.0
    }

    async fn flow_start(&self, req: AuthFlowStartRequest) -> Result<AuthFlowStep, ProviderError> {
        if req.flow_id != PROBE {
            return Err(unsupported_flow());
        }
        let auth = resolve(false).await?;
        let mut summary = summary("Google Application Default Credentials");
        summary.expires_at_ms = auth.expires_at_ms;
        Ok(AuthFlowStep::Completed {
            credential_payload: json!({}),
            summary,
            principal_fingerprint: auth.principal_fingerprint,
        })
    }

    async fn flow_continue(
        &self,
        _: AuthFlowContinueRequest,
    ) -> Result<AuthFlowStep, ProviderError> {
        Err(unsupported_flow())
    }

    async fn resolve(&self, req: AuthResolveRequest) -> Result<AuthResolveResponse, ProviderError> {
        resolve(req.force_refresh).await
    }
}
