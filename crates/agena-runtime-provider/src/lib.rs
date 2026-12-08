//! # agena-runtime-provider
//!
//! Runtime model-provider registry, execution adapter layer, and authentication runtime.
//!
//! ## Architecture
//! - **Runtime registry & dispatch (`provider::ProviderRegistry`, `provider::ModelRuntime`)**:
//!   Maintains registered provider runtimes, resolves `ModelRef` targets, enforces
//!   per-route circuit breakers, retry budgets, stream prefix replay, Tool API
//!   validation/repair, and usage cost hydration.
//! - **Multi-adapter & catalog composition (`provider::MultiAdapterProvider`, `provider::CatalogedModelsProvider`)**:
//!   Routes model requests across protocol adapters and overlays catalog baselines
//!   without mutating underlying provider implementations.
//! - **Authentication & credential vault (`provider::auth`, `provider::credential`)**:
//!   Hosts `AuthMethodRegistry`, `AuthFlowEngine`, `CredentialVault`, OAuth helpers,
//!   and `ManagedCredential` for request-time token resolution, refresh, and signing.
//! - **Streaming & configuration support (`provider_sse`, `config_support`)**:
//!   Provides bounded SSE/NDJSON decoders, draft/saved model-probe targets, local
//!   model selection projections, and catalog priority policies.
//!
//! ## Architecture Position
//!
//! See the workspace overview in [agena_docs](../agena_docs/index.html).
//!
//! - **Upstream callers**: Extended with protocol-specific adapters by
//!   [agena_runtime_provider_adapters](../agena_runtime_provider_adapters/index.html)
//!   and invoked by [agena_runtime_session](../agena_runtime_session/index.html)
//!   and [agena_runtime](../agena_runtime/index.html) during model execution
//!   and runtime composition.
//! - **Downstream dependencies**: Implements and orchestrates contracts from
//!   [agena_provider](../agena_provider/index.html) and
//!   [agena_domain](../agena_domain/index.html), integrating
//!   [agena_runtime_config](../agena_runtime_config/index.html),
//!   [agena_secret_store](../agena_secret_store/index.html),
//!   [agena_plugin_host](../agena_plugin_host/index.html),
//!   [agena_provider_google_auth](../agena_provider_google_auth/index.html),
//!   [agena_tool_api](../agena_tool_api/index.html),
//!   [agena_async](../agena_async/index.html), and
//!   [agena_failure](../agena_failure/index.html).
//!
//! ## Quick Example
//!
//! ```rust,no_run
//! use agena_runtime_provider::{ProviderError, ProviderRegistry, ProviderRequestContext};
//!
//! async fn inspect_provider_registry() -> Result<(), ProviderError> {
//!     let registry = ProviderRegistry::new();
//!     let _registered = registry.provider_ids();
//!
//!     if registry.get("openai").is_some() {
//!         let _models = registry.list_models("openai").await?;
//!     }
//!     let _ctx = ProviderRequestContext {
//!         provider_id: "openai".into(),
//!         model_id: "gpt-5".into(),
//!     };
//!     Ok(())
//! }
//! ```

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
    /// Invalid provider, adapter, auth, or model-routing configuration.
    #[error("configuration error: {0}")]
    Config(String),
    /// Unclassified provider-side failure or protocol error.
    #[error("provider error: {0}")]
    Provider(String),
    /// Persistence or secret-store failure while managing credentials.
    #[error("database error: {0}")]
    Database(String),
    /// JSON serialization or deserialization failure.
    #[error("serde json error: {0}")]
    SerdeJson(#[from] serde_json::Error),
    /// Transport-level HTTP client failure (with URL credentials/query stripped).
    #[error("http client error: {0}")]
    Http(#[source] reqwest::Error),
    /// Local I/O error during provider or media handling.
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// Non-success HTTP response classified into a `ProviderErrorKind`.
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
    /// Structured provider error classified outside an HTTP status code.
    #[error("{provider} provider error: {message} (kind={kind:?}, retryable={retryable})")]
    ProviderClassified {
        provider: String,
        message: String,
        kind: ProviderErrorKind,
        retryable: bool,
        retry_after: Option<Duration>,
        should_retry: Option<bool>,
    },
    /// Inline media attachments exceed the protocol's encoded byte budget.
    #[error("{protocol} inline media exceeds the {limit}-byte encoded payload budget")]
    MediaBudgetExceeded {
        protocol: &'static str,
        limit: usize,
    },
    /// Unexpected internal runtime or task failure.
    #[error("internal error: {0}")]
    Internal(String),
}

impl ProviderError {
    /// Returns the provider-requested retry delay (`Retry-After`), if present.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            Self::HttpStatus { retry_after, .. } | Self::ProviderClassified { retry_after, .. } => {
                *retry_after
            }
            _ => None,
        }
    }

    /// Returns an explicit provider retry hint (`Some(true)` / `Some(false)`), if present.
    pub fn should_retry(&self) -> Option<bool> {
        match self {
            Self::HttpStatus { should_retry, .. }
            | Self::ProviderClassified { should_retry, .. } => *should_retry,
            _ => None,
        }
    }

    /// Constructs a classified `ProviderError::ProviderClassified` error.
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

    /// Returns `true` if this error is eligible for automatic retry under the registry policy.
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

    /// Maps this error to a normalized `ProviderErrorKind`, when applicable.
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
    /// Target provider identifier.
    pub provider_id: String,
    /// Target model identifier.
    pub model_id: String,
}
