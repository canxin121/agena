use agena_provider::{
    AuthFlowContinueRequest, AuthFlowStartRequest, AuthFlowStep, AuthMethodDescriptor,
    AuthMethodId, AuthResolveRequest, AuthResolveResponse,
};
use agena_runtime_provider::ProviderAuthMethod;
use async_trait::async_trait;

use super::{STANDARD_HTTP, Values, descriptor, resolved, unsupported_flow};
use crate::ProviderError;

pub(super) struct NoneAuth(AuthMethodDescriptor);

impl NoneAuth {
    pub(super) fn new() -> Self {
        Self(descriptor(
            AuthMethodId::core_none(),
            "No authentication",
            "Connect to a server that accepts unauthenticated requests.",
            STANDARD_HTTP,
        ))
    }
}

#[async_trait]
impl ProviderAuthMethod for NoneAuth {
    fn descriptor(&self) -> &AuthMethodDescriptor {
        &self.0
    }

    fn static_principal_fingerprint(&self, _: &Values) -> Option<String> {
        Some("none".to_owned())
    }

    async fn flow_start(&self, _: AuthFlowStartRequest) -> Result<AuthFlowStep, ProviderError> {
        Err(unsupported_flow())
    }

    async fn flow_continue(
        &self,
        _: AuthFlowContinueRequest,
    ) -> Result<AuthFlowStep, ProviderError> {
        Err(unsupported_flow())
    }

    async fn resolve(&self, _: AuthResolveRequest) -> Result<AuthResolveResponse, ProviderError> {
        Ok(resolved("none".into()))
    }
}
