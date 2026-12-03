//! Versioned provider authentication ABI over the plugin service transport.

pub use agena_provider::{
    AdapterDialectPatch, AuthDiscoverModelsRequest, AuthDiscoverModelsResponse,
    AuthFlowContinueRequest, AuthFlowDescriptor, AuthFlowKind, AuthFlowStartRequest, AuthFlowStep,
    AuthMethodDescriptor, AuthMethodId, AuthResolveReason, AuthResolveRequest, AuthResolveResponse,
    AuthRevokeRequest, AuthRevokeResponse, AuthSignRequest, AuthSignResponse, CredentialId,
    CredentialLifecycleState, CredentialSummary, DialectRequestRules, OAuthCallbackMode,
    PROVIDER_AUTH_API_VERSION, PROVIDER_AUTH_SERVICE, ProviderAuthDescribeRequest,
    ProviderAuthDescribeResponse, PublicAuthFlowStep,
};
use serde_json::Value;

use crate::{
    PluginError, PluginResult, PluginServiceInvokeExt, PluginServiceInvokeInput, async_trait,
    encode_service_output, service_method_for,
};

pub const METHOD_DESCRIBE: &str = "describe";
pub const METHOD_FLOW_START: &str = "flow_start";
pub const METHOD_FLOW_CONTINUE: &str = "flow_continue";
pub const METHOD_RESOLVE: &str = "resolve";
pub const METHOD_SIGN_REQUEST: &str = "sign_request";
pub const METHOD_DISCOVER_MODELS: &str = "discover_models";
pub const METHOD_REVOKE: &str = "revoke";

/// Declare the required provider-auth methods and any optional methods the plugin implements.
pub fn provider_auth_export(
    supports_signing: bool,
    supports_discovery: bool,
    supports_revoke: bool,
) -> crate::PluginServiceExport {
    let mut export =
        crate::PluginServiceExport::new(PROVIDER_AUTH_SERVICE, PROVIDER_AUTH_API_VERSION)
            .with_method(service_method_for::<
                ProviderAuthDescribeRequest,
                ProviderAuthDescribeResponse,
            >(METHOD_DESCRIBE))
            .with_method(service_method_for::<AuthFlowStartRequest, AuthFlowStep>(
                METHOD_FLOW_START,
            ))
            .with_method(service_method_for::<AuthFlowContinueRequest, AuthFlowStep>(
                METHOD_FLOW_CONTINUE,
            ))
            .with_method(
                service_method_for::<AuthResolveRequest, AuthResolveResponse>(METHOD_RESOLVE),
            );
    if supports_signing {
        export = export.with_method(service_method_for::<AuthSignRequest, AuthSignResponse>(
            METHOD_SIGN_REQUEST,
        ));
    }
    if supports_discovery {
        export = export.with_method(service_method_for::<
            AuthDiscoverModelsRequest,
            AuthDiscoverModelsResponse,
        >(METHOD_DISCOVER_MODELS));
    }
    if supports_revoke {
        export = export.with_method(service_method_for::<AuthRevokeRequest, AuthRevokeResponse>(
            METHOD_REVOKE,
        ));
    }
    export
}

/// Typed operations for a plugin exporting [`PROVIDER_AUTH_SERVICE`] v1.
#[async_trait]
pub trait ProviderAuthPluginHandler: Send + Sync {
    async fn describe(
        &self,
        input: ProviderAuthDescribeRequest,
    ) -> PluginResult<ProviderAuthDescribeResponse>;

    async fn flow_start(&self, input: AuthFlowStartRequest) -> PluginResult<AuthFlowStep>;

    async fn flow_continue(&self, input: AuthFlowContinueRequest) -> PluginResult<AuthFlowStep>;

    async fn resolve(&self, input: AuthResolveRequest) -> PluginResult<AuthResolveResponse>;

    async fn sign_request(&self, _input: AuthSignRequest) -> PluginResult<AuthSignResponse> {
        Err(PluginError::not_implemented(METHOD_SIGN_REQUEST))
    }

    async fn discover_models(
        &self,
        _input: AuthDiscoverModelsRequest,
    ) -> PluginResult<AuthDiscoverModelsResponse> {
        Err(PluginError::not_implemented(METHOD_DISCOVER_MODELS))
    }

    async fn revoke(&self, _input: AuthRevokeRequest) -> PluginResult<AuthRevokeResponse> {
        Err(PluginError::not_implemented(METHOD_REVOKE))
    }
}

/// Call from [`crate::Plugin::service_invoke`] to route provider-auth requests to a typed handler.
pub async fn dispatch_provider_auth_service<H: ProviderAuthPluginHandler>(
    handler: &H,
    input: PluginServiceInvokeInput,
) -> PluginResult<Value> {
    if input.service != PROVIDER_AUTH_SERVICE || input.api_version != PROVIDER_AUTH_API_VERSION {
        return Err(PluginError::not_implemented(format!(
            "{}@v{}",
            input.service, input.api_version
        )));
    }

    match input.method.as_str() {
        METHOD_DESCRIBE => encode_service_output(handler.describe(input.decode()?).await?),
        METHOD_FLOW_START => encode_service_output(handler.flow_start(input.decode()?).await?),
        METHOD_FLOW_CONTINUE => {
            encode_service_output(handler.flow_continue(input.decode()?).await?)
        }
        METHOD_RESOLVE => encode_service_output(handler.resolve(input.decode()?).await?),
        METHOD_SIGN_REQUEST => encode_service_output(handler.sign_request(input.decode()?).await?),
        METHOD_DISCOVER_MODELS => {
            encode_service_output(handler.discover_models(input.decode()?).await?)
        }
        METHOD_REVOKE => encode_service_output(handler.revoke(input.decode()?).await?),
        method => Err(PluginError::not_implemented(method)),
    }
}

#[cfg(test)]
mod tests;
