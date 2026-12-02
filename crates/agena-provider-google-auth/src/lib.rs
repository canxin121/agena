//! Concrete Google Application Default Credentials adapter.
//!
//! This leaf owns the `gcp_auth` SDK interaction. Higher layers retain their
//! credential cache, provider-specific provenance, and error presentation but
//! do not compile or name Google SDK types directly.

use std::{fmt, time::SystemTime};

#[cfg(not(all(target_arch = "aarch64", target_endian = "big")))]
mod adc;

/// Error resolving Google Application Default Credentials.
#[derive(Clone, Debug, thiserror::Error)]
pub enum GoogleAdcError {
    #[error("initializing Google ADC provider: {0}")]
    Provider(String),
    #[error("obtaining Google ADC access token: {0}")]
    Token(String),
}

/// Classification of a Google ADC resolution failure.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum GoogleAdcErrorKind {
    /// Credentials are missing, malformed, or unsupported.
    Configuration,
    /// The credentials are invalid or were rejected.
    Authentication,
    /// The token request failed and can be retried.
    Transient,
    /// The failure has no more specific classification.
    Other,
}

/// A Google ADC resolution failure and its original provider or token diagnostic.
#[derive(Clone, Debug, thiserror::Error)]
#[error("{error}")]
pub struct GoogleAdcResolvedError {
    pub kind: GoogleAdcErrorKind,
    #[source]
    pub error: GoogleAdcError,
}

impl GoogleAdcResolvedError {
    pub fn is_retryable(&self) -> bool {
        self.kind == GoogleAdcErrorKind::Transient
    }

    pub fn is_authentication(&self) -> bool {
        self.kind == GoogleAdcErrorKind::Authentication
    }

    pub fn is_configuration(&self) -> bool {
        self.kind == GoogleAdcErrorKind::Configuration
    }
}

/// A Google ADC access token and its expiration time, when available.
#[derive(Clone)]
pub struct GoogleAdcToken {
    pub access_token: String,
    pub expires_at: Option<SystemTime>,
}

impl fmt::Debug for GoogleAdcToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GoogleAdcToken")
            .field("access_token", &"[REDACTED]")
            .field("expires_at", &self.expires_at)
            .finish()
    }
}

/// Resolve a Google ADC access token with the cloud-platform scope.
///
/// The cached provider refreshes expiring tokens. A forced refresh discards the
/// cached provider and its token, sharing any fresh initialization in progress.
pub async fn resolve_token(force_refresh: bool) -> Result<GoogleAdcToken, GoogleAdcResolvedError> {
    #[cfg(not(all(target_arch = "aarch64", target_endian = "big")))]
    {
        adc::resolve_token(force_refresh).await
    }
    #[cfg(all(target_arch = "aarch64", target_endian = "big"))]
    {
        let _ = force_refresh;
        Err(GoogleAdcResolvedError {
            kind: GoogleAdcErrorKind::Configuration,
            error: GoogleAdcError::Provider(
                "Google ADC is unavailable on big-endian AArch64 builds".to_owned(),
            ),
        })
    }
}

/// Discard the cached ADC provider and invalidate any in-flight result.
pub fn invalidate_cached_provider() {
    #[cfg(not(all(target_arch = "aarch64", target_endian = "big")))]
    adc::invalidate_cached_provider();
}

/// Resolve a Google ADC access token with the scope required by Google model
/// provider adapters.
pub async fn access_token() -> Result<String, GoogleAdcError> {
    resolve_token(false)
        .await
        .map(|token| token.access_token)
        .map_err(|error| error.error)
}
