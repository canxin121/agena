//! Error types and response mapping for the API server transports.

use agena_api::error::ApiError;
use agena_application::{ApplicationError, provider_studio::ProviderStudioSaveError};
use agena_failure::FailureCategory;
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};

/// HTTP/WS/IPC adapter for the shared application failure. It does not create
/// a second error identity or copy diagnostics into the protocol envelope.
#[derive(Debug)]
pub struct ServerError {
    application: ApplicationError,
}

impl ServerError {
    /// Wraps a domain/runtime `Failure` into a server error.
    pub fn from_failure(failure: agena_failure::Failure) -> Self {
        ApplicationError::from_failure(failure).into()
    }

    /// Wraps a `Failure` with an additional internal diagnostic string for server logging.
    pub fn from_failure_with_diagnostic(
        failure: agena_failure::Failure,
        diagnostic: impl std::fmt::Display,
    ) -> Self {
        ApplicationError::from_failure_with_diagnostic(failure, diagnostic).into()
    }

    /// Creates a `400 Bad Request` error with a user-facing static message.
    pub fn bad_request(message: &'static str) -> Self {
        ApplicationError::bad_request(message).into()
    }

    /// Creates a `400 Bad Request` error with a static message and internal diagnostic detail.
    pub fn bad_request_with_diagnostic(
        message: &'static str,
        diagnostic: impl std::fmt::Display,
    ) -> Self {
        ApplicationError::bad_request_with_diagnostic(message, diagnostic).into()
    }

    /// Creates a `400 Bad Request` error capturing the supplied source error as diagnostics.
    pub fn bad_request_error(error: &(dyn std::error::Error + 'static)) -> Self {
        ApplicationError::bad_request_error(error).into()
    }

    /// Creates a `404 Not Found` error with a user-facing static message.
    pub fn not_found(message: &'static str) -> Self {
        ApplicationError::not_found(message).into()
    }

    /// Creates a `404 Not Found` error with a static message and internal diagnostic detail.
    pub fn not_found_with_diagnostic(
        message: &'static str,
        diagnostic: impl std::fmt::Display,
    ) -> Self {
        ApplicationError::not_found_with_diagnostic(message, diagnostic).into()
    }

    /// Creates a `409 Conflict` error with a user-facing static message.
    pub fn conflict(message: &'static str) -> Self {
        ApplicationError::conflict(message).into()
    }

    /// Creates a `409 Conflict` error with a static message and internal diagnostic detail.
    pub fn conflict_with_diagnostic(
        message: &'static str,
        diagnostic: impl std::fmt::Display,
    ) -> Self {
        ApplicationError::conflict_with_diagnostic(message, diagnostic).into()
    }

    /// Creates a `503 Service Unavailable` error with an internal diagnostic message.
    pub fn service_unavailable(diagnostic: impl std::fmt::Display) -> Self {
        ApplicationError::service_unavailable(diagnostic).into()
    }

    /// Creates a `500 Internal Server Error` with an internal diagnostic message.
    pub fn internal(diagnostic: impl std::fmt::Display) -> Self {
        ApplicationError::internal(diagnostic).into()
    }

    /// Creates a `500 Internal Server Error` capturing the supplied source error as diagnostics.
    pub fn internal_error(error: &(dyn std::error::Error + 'static)) -> Self {
        ApplicationError::internal_error(error).into()
    }

    /// Logs any attached internal diagnostic and converts this error into a wire `ApiError`.
    pub fn into_api(self) -> ApiError {
        if let Some(diagnostic) = self.application.diagnostic_message() {
            if matches!(
                self.application.failure.category,
                FailureCategory::Internal
                    | FailureCategory::DataCorruption
                    | FailureCategory::DependencyUnavailable
                    | FailureCategory::Timeout
            ) {
                tracing::error!(
                    failure_id = %self.application.failure.id,
                    failure_code = %self.application.failure.code,
                    diagnostic,
                    "request failed"
                );
            } else {
                tracing::warn!(
                    failure_id = %self.application.failure.id,
                    failure_code = %self.application.failure.code,
                    diagnostic,
                    "request rejected"
                );
            }
        }
        ApiError::from_failure(*self.application.failure)
    }

    /// Maps the underlying `FailureCategory` to its HTTP status code.
    pub fn status(&self) -> StatusCode {
        match self.application.failure.category {
            FailureCategory::InvalidInput => StatusCode::BAD_REQUEST,
            FailureCategory::ProtocolFailure => {
                if self.application.failure.responsibility
                    == agena_failure::FailureResponsibility::Dependency
                {
                    StatusCode::BAD_GATEWAY
                } else {
                    StatusCode::BAD_REQUEST
                }
            }
            FailureCategory::NotFound => StatusCode::NOT_FOUND,
            FailureCategory::Conflict => StatusCode::CONFLICT,
            FailureCategory::PermissionRequired | FailureCategory::PermissionDenied => {
                StatusCode::FORBIDDEN
            }
            FailureCategory::AuthenticationRequired => StatusCode::UNAUTHORIZED,
            FailureCategory::RateLimited => StatusCode::TOO_MANY_REQUESTS,
            FailureCategory::QuotaExceeded => StatusCode::PAYMENT_REQUIRED,
            FailureCategory::Timeout => StatusCode::GATEWAY_TIMEOUT,
            FailureCategory::DependencyUnavailable => StatusCode::SERVICE_UNAVAILABLE,
            FailureCategory::DataCorruption | FailureCategory::Internal => {
                StatusCode::INTERNAL_SERVER_ERROR
            }
        }
    }
}

impl std::fmt::Display for ServerError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.application.fmt(formatter)
    }
}

impl std::error::Error for ServerError {}

impl IntoResponse for ServerError {
    fn into_response(self) -> Response {
        let status = self.status();
        if let Some(validation) = self.application.provider_studio_validation_response() {
            return (status, Json(validation)).into_response();
        }
        (status, Json(self.into_api())).into_response()
    }
}

impl From<ApplicationError> for ServerError {
    fn from(application: ApplicationError) -> Self {
        Self { application }
    }
}

impl From<ProviderStudioSaveError> for ServerError {
    fn from(error: ProviderStudioSaveError) -> Self {
        ApplicationError::from(error).into()
    }
}
