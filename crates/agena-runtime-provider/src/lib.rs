//! # agena-runtime-provider
//!
//! Provider-facing contracts reserved for the runtime provider layer.
//!
//! Owns the provider adapter contract ([`provider`]), configuration support
//! ([`config_support`]), SSE handling ([`provider_sse`]), the provider error
//! type ([`ProviderError`]), request context ([`ProviderRequestContext`]),
//! and model selection and priorities.

pub mod config_support;
pub mod provider;
mod provider_model_selection;
mod provider_priorities;
pub mod provider_sse;

pub use provider::auth::{
    AuthFlowContinueInput, AuthFlowEngine, AuthFlowError, AuthFlowExecutionResult,
    AuthFlowStartInput, AuthMethodRegistry, CREDENTIAL_VAULT_NAMESPACE, CredentialVault,
    DEFAULT_STAGED_CREDENTIAL_TTL_MS, PluginAuthMethodAdapter, PluginAuthRegistrationError,
    ProviderAuthMethod, StoredCredential, StoredCredentialMetadata, validate_endpoint_override,
};
pub use provider::{
    CatalogedModelsProvider, ManagedCredential, ModelRuntime, MultiAdapterProvider,
    ProviderModelRoute, ProviderRegistry, ProviderRequestHeaderHook, ResolvedAuthMaterial,
    catalog_decoration_source, parse_sap_ai_core_service_key, project_classifier_input_run_text,
    with_request_cancellation, with_request_header_hook,
};
pub use provider_model_selection::*;
pub use provider_priorities::*;
pub use provider_sse::*;

use agena_provider::ProviderErrorKind;
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
/// Error from the provider runtime.
pub enum ProviderError {
    #[error("configuration error: {0}")]
    Config(String),
    #[error("provider error: {0}")]
    Provider(String),
    #[error("database error: {0}")]
    Database(String),
    #[error("serde json error: {0}")]
    SerdeJson(#[from] serde_json::Error),
    #[error("http client error: {0}")]
    Http(#[source] reqwest::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    #[error(
        "{provider} api request failed with status {status}: {body} (kind={kind:?}, retryable={retryable})"
    )]
    HttpStatus {
        provider: String,
        status: reqwest::StatusCode,
        body: String,
        kind: ProviderErrorKind,
        retryable: bool,
        retry_after: Option<Duration>,
        should_retry: Option<bool>,
    },
    #[error("{provider} provider error: {message} (kind={kind:?}, retryable={retryable})")]
    ProviderClassified {
        provider: String,
        message: String,
        kind: ProviderErrorKind,
        retryable: bool,
        retry_after: Option<Duration>,
        should_retry: Option<bool>,
    },
    #[error("{protocol} inline media exceeds the {limit}-byte encoded payload budget")]
    MediaBudgetExceeded {
        protocol: &'static str,
        limit: usize,
    },
    #[error("internal error: {0}")]
    Internal(String),
}

impl ProviderError {
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::HttpStatus { retry_after, .. } | Self::ProviderClassified { retry_after, .. } => {
                *retry_after
            }
            _ => None,
        }
    }

    pub fn should_retry(&self) -> Option<bool> {
        match self {
            Self::HttpStatus { should_retry, .. }
            | Self::ProviderClassified { should_retry, .. } => *should_retry,
            _ => None,
        }
    }

    pub fn classified(
        provider: impl Into<String>,
        kind: ProviderErrorKind,
        message: impl Into<String>,
        retryable: bool,
    ) -> Self {
        Self::ProviderClassified {
            provider: provider.into(),
            message: message.into(),
            kind,
            retryable,
            retry_after: None,
            should_retry: None,
        }
    }

    pub fn retryable(&self) -> bool {
        if let Some(should_retry) = self.should_retry() {
            return should_retry
                && !matches!(
                    self.provider_error_kind(),
                    Some(
                        ProviderErrorKind::Authentication
                            | ProviderErrorKind::QuotaExceeded
                            | ProviderErrorKind::ContextOverflow
                            | ProviderErrorKind::Misconfiguration
                            | ProviderErrorKind::ToolProtocolViolation
                    ),
                );
        }
        match self {
            Self::HttpStatus { retryable, .. } | Self::ProviderClassified { retryable, .. } => {
                *retryable
            }
            Self::Http(error) => {
                // Body/decode failures (connection dropped mid-response, invalid
                // chunk encoding) are transient transport conditions exactly like
                // timeouts and connect failures: they must enter the retry loop
                // instead of failing the run immediately.
                error.is_timeout()
                    || error.is_connect()
                    || error.is_body()
                    || error.is_decode()
                    || (error.is_request() && !error.is_builder() && !error.is_redirect())
            }
            _ => false,
        }
    }

    pub fn provider_error_kind(&self) -> Option<ProviderErrorKind> {
        match self {
            Self::HttpStatus { kind, .. } | Self::ProviderClassified { kind, .. } => Some(*kind),
            Self::Http(error) if error.is_timeout() => Some(ProviderErrorKind::Timeout),
            Self::Http(error) if error.is_decode() && !error.is_body() => {
                Some(ProviderErrorKind::MalformedResponse)
            }
            Self::Http(_) => Some(ProviderErrorKind::Unavailable),
            Self::SerdeJson(_) => Some(ProviderErrorKind::MalformedResponse),
            Self::MediaBudgetExceeded { .. } => Some(ProviderErrorKind::InvalidRequest),
            _ => None,
        }
    }
}

impl From<reqwest::Error> for ProviderError {
    fn from(error: reqwest::Error) -> Self {
        Self::Http(sanitize_reqwest_error(error))
    }
}

pub(crate) fn sanitize_reqwest_error(mut error: reqwest::Error) -> reqwest::Error {
    if let Some(url) = error.url_mut() {
        url.set_query(None);
        url.set_fragment(None);
        let _ = url.set_password(None);
        let _ = url.set_username("");
    }
    error
}

impl From<agena_provider::ToolStreamError> for ProviderError {
    fn from(error: agena_provider::ToolStreamError) -> Self {
        Self::Provider(agena_failure::diagnostic::format_error_chain(&error))
    }
}

impl From<agena_provider::ProviderToolModeViolation> for ProviderError {
    fn from(error: agena_provider::ProviderToolModeViolation) -> Self {
        Self::Provider(agena_failure::diagnostic::format_error_chain(&error))
    }
}

impl From<ProviderJsonStreamError> for ProviderError {
    fn from(error: ProviderJsonStreamError) -> Self {
        provider::utils::json_stream_error("stream", error)
    }
}

impl From<agena_runtime_config::ConfigError> for ProviderError {
    fn from(error: agena_runtime_config::ConfigError) -> Self {
        Self::Config(agena_failure::diagnostic::format_error_chain(&error))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Context of a provider request.
pub struct ProviderRequestContext {
    pub provider_id: String,
    pub model_id: String,
}
