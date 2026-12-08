//! Provider Studio configuration editing and validation.

pub(crate) mod catalog;
pub(crate) mod save;

use crate::ApplicationError;
use agena_provider::ProviderDraftValidationError;

pub use agena_api::management::provider::{
    ProviderStudioSaveResult, ProviderStudioSaveValidationResponse, ProviderStudioValidationField,
    ProviderStudioValidationProblem,
};
pub use agena_provider::{
    ProviderAdapterDraft, ProviderConfigDraft, ProviderConfiguredAdapterUserAgent,
    ProviderDraftAuth, ProviderDraftUserAgentEdit, ProviderNetworkDraft,
};

#[derive(Debug)]
/// Error returned when validating or saving a Provider Studio draft fails.
pub enum ProviderStudioSaveError {
    Validation(ProviderStudioValidationProblem),
    Other(ApplicationError),
}

impl ProviderStudioSaveError {
    fn validation(
        field: ProviderStudioValidationField,
        path: impl Into<Option<String>>,
        message: impl Into<String>,
    ) -> Self {
        Self::Validation(ProviderStudioValidationProblem {
            field,
            path: path.into(),
            message: message.into(),
        })
    }
}

impl std::fmt::Display for ProviderStudioSaveError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Validation(problem) => formatter.write_str(&problem.message),
            Self::Other(error) => error.fmt(formatter),
        }
    }
}

impl std::error::Error for ProviderStudioSaveError {}

impl From<ApplicationError> for ProviderStudioSaveError {
    fn from(error: ApplicationError) -> Self {
        Self::Other(error)
    }
}

impl From<ProviderStudioSaveError> for ApplicationError {
    fn from(error: ProviderStudioSaveError) -> Self {
        match error {
            ProviderStudioSaveError::Validation(problem) => {
                Self::from_provider_studio_validation(problem)
            }
            ProviderStudioSaveError::Other(error) => error,
        }
    }
}

impl From<ProviderDraftValidationError> for ProviderStudioSaveError {
    fn from(error: ProviderDraftValidationError) -> Self {
        use ProviderDraftValidationError::*;
        use ProviderStudioValidationField as Field;

        let (field, path) = match &error {
            InvalidProviderId => (Field::ProviderId, "/provider_id".to_owned()),
            InvalidSourceProviderId => (Field::ProviderId, "/source_provider_id".to_owned()),
            InvalidBaseUrl => (Field::EndpointBaseUrl, "/endpoint/base_url".to_owned()),
            AuthMethodMismatch { .. } => (Field::AuthMethod, "/auth/method".to_owned()),
            SensitiveAuthConfig => (Field::AuthConfig, "/auth/config".to_owned()),
            InvalidAuthConfig(error) => {
                return Self::validation(Field::AuthConfig, error.path.clone(), &error.message);
            }
            InvalidAdapterId | NoAdaptersSelected => (Field::Adapter, "/adapters".to_owned()),
            UnsupportedProtocol { adapter_id, .. } => (
                Field::Adapter,
                format!("/adapters/{}", json_pointer_segment(adapter_id)),
            ),
            UnsupportedAdapterUserAgent { adapter_id } | InvalidUserAgent { adapter_id } => (
                Field::UserAgent,
                format!(
                    "/adapters/{}/user_agent_edit",
                    json_pointer_segment(adapter_id)
                ),
            ),
        };
        Self::validation(field, path, error.to_string())
    }
}

fn json_pointer_segment(segment: &str) -> String {
    segment.replace('~', "~0").replace('/', "~1")
}
