use std::{collections::BTreeMap, fmt};

use agena_provider::{
    AuthMethodDescriptor, AuthMethodId, CredentialId, CredentialLifecycleState, CredentialSummary,
    PublicAuthFlowStep,
};
use agena_runtime_provider::AuthFlowError;
use async_trait::async_trait;
use serde_json::Value;

pub use agena_runtime_provider::AuthFlowContinueInput as RuntimeAuthFlowContinue;
pub use agena_session_api::management::provider::ProviderAvailabilityStatus;

/// Error returned by `RuntimeProviderAuthService` credential and login-flow operations.
#[derive(Debug, thiserror::Error)]
pub enum RuntimeProviderAuthError {
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    InvalidInput(String),
    #[error("{0}")]
    Unavailable(String),
    #[error(transparent)]
    Internal(#[from] anyhow::Error),
}

impl From<AuthFlowError> for RuntimeProviderAuthError {
    fn from(error: AuthFlowError) -> Self {
        match error {
            AuthFlowError::NotFound(message) => Self::NotFound(message),
            AuthFlowError::InvalidInput(message) => Self::InvalidInput(message),
            AuthFlowError::TooManyFlows(message) => Self::Unavailable(message),
            AuthFlowError::Provider(error) => Self::Internal(error.into()),
        }
    }
}

/// Provider authentication and credential management for the active runtime.
#[async_trait]
pub trait RuntimeProviderAuthService: Send + Sync {
    fn list_auth_methods(&self) -> Vec<AuthMethodDescriptor>;
    fn provider_availability(&self) -> BTreeMap<String, ProviderAvailabilityStatus>;

    async fn list_credentials(
        &self,
    ) -> Result<Vec<RuntimeCredentialRecord>, RuntimeProviderAuthError>;
    async fn get_credential(
        &self,
        id: &CredentialId,
    ) -> Result<Option<RuntimeCredentialRecord>, RuntimeProviderAuthError>;
    async fn delete_credential(&self, id: &CredentialId) -> Result<bool, RuntimeProviderAuthError>;
    async fn refresh_credential(
        &self,
        id: &CredentialId,
    ) -> Result<RuntimeCredentialRecord, RuntimeProviderAuthError>;
    async fn promote_staged_credential(
        &self,
        id: &CredentialId,
    ) -> Result<RuntimeCredentialRecord, RuntimeProviderAuthError>;

    async fn start_auth_flow(
        &self,
        req: RuntimeAuthFlowStart,
    ) -> Result<RuntimeAuthFlowResult, RuntimeProviderAuthError>;
    async fn continue_auth_flow(
        &self,
        flow_id: &str,
        req: RuntimeAuthFlowContinue,
    ) -> Result<RuntimeAuthFlowResult, RuntimeProviderAuthError>;
    async fn cancel_auth_flow(&self, flow_id: &str) -> bool;
}

/// Public metadata for a vault credential.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeCredentialRecord {
    pub credential_id: CredentialId,
    pub method_id: AuthMethodId,
    pub owner_plugin: Option<String>,
    pub state: CredentialLifecycleState,
    pub summary: CredentialSummary,
    pub bound_providers: Vec<String>,
    pub refresh_supported: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// Parameters required to start an interactive provider authentication flow.
#[derive(Clone)]
pub struct RuntimeAuthFlowStart {
    pub method_id: AuthMethodId,
    /// ID of the login flow declared by the auth method.
    pub flow_id: String,
    pub config: BTreeMap<String, Value>,
    pub form_values: BTreeMap<String, Value>,
    pub redirect_uri: Option<String>,
    pub target_provider_id: Option<String>,
    pub staged: bool,
}

impl fmt::Debug for RuntimeAuthFlowStart {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RuntimeAuthFlowStart")
            .field("method_id", &self.method_id)
            .field("flow_id", &self.flow_id)
            .field("target_provider_id", &self.target_provider_id)
            .field("staged", &self.staged)
            .finish_non_exhaustive()
    }
}

/// Result of starting or advancing an interactive provider authentication flow.
#[derive(Debug, Clone, PartialEq)]
pub struct RuntimeAuthFlowResult {
    /// ID of the running flow, used to continue or cancel it.
    pub flow_id: String,
    pub method_id: AuthMethodId,
    pub step: PublicAuthFlowStep,
    /// Completed flows return the persisted credential for the caller to bind.
    pub credential: Option<RuntimeCredentialRecord>,
}
