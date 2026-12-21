use std::sync::Arc;

use agena_provider::{
    AdapterDialectPatch, AuthFlowContinueRequest, AuthFlowStartRequest, AuthFlowStep,
    AuthMethodDescriptor, AuthMethodId, AuthResolveRequest, AuthResolveResponse,
    CLINE_API_BASE_URL, DialectRequestRules, ModelListFormat, ProviderCapabilityFamilyConfig,
    cline_api_protocol_paths,
};
use agena_runtime_config::ConfigEnvironment;
use agena_runtime_provider::ProviderAuthMethod;
use async_trait::async_trait;

use super::{Values, core_api_key::ApiKeyAuth, descriptor};
use crate::ProviderError;

pub(super) struct ClineAuth(ApiKeyAuth);

impl ClineAuth {
    pub(super) fn new(env: Arc<dyn ConfigEnvironment>) -> Self {
        let mut descriptor = descriptor(
            AuthMethodId::builtin_cline(),
            "Cline API",
            "Connect to Cline with a Cline API key.",
            &["openai_chat_completions"],
        );
        descriptor.dialect = Some(AdapterDialectPatch {
            default_base_url: Some(CLINE_API_BASE_URL.into()),
            default_protocol_paths: Some(cline_api_protocol_paths()),
            default_models_url: Some(
                "https://api.cline.bot/api/v1/ai/cline/recommended-models".into(),
            ),
            capability_family: Some(ProviderCapabilityFamilyConfig::OpenAiCompatible),
            request_rules: DialectRequestRules {
                model_list_format: Some(ModelListFormat::ClineRecommended),
                ..Default::default()
            },
            ..Default::default()
        });
        Self(ApiKeyAuth::with_descriptor(env, descriptor))
    }
}

#[async_trait]
impl ProviderAuthMethod for ClineAuth {
    fn descriptor(&self) -> &AuthMethodDescriptor {
        self.0.descriptor()
    }

    fn static_principal_fingerprint(&self, config: &Values) -> Option<String> {
        self.0.static_principal_fingerprint(config)
    }

    async fn flow_start(&self, req: AuthFlowStartRequest) -> Result<AuthFlowStep, ProviderError> {
        self.0.flow_start(req).await
    }

    async fn flow_continue(
        &self,
        req: AuthFlowContinueRequest,
    ) -> Result<AuthFlowStep, ProviderError> {
        self.0.flow_continue(req).await
    }

    async fn resolve(&self, req: AuthResolveRequest) -> Result<AuthResolveResponse, ProviderError> {
        self.0.resolve(req).await
    }
}
