//! Concrete AWS credential-chain adapter for Amazon Bedrock.
//!
//! Runtime-owned Bedrock request projection and signing use the public
//! credential value below, while this leaf is the only workspace package that
//! constructs an AWS SDK config/provider chain.

use std::{
    collections::HashMap,
    error::Error,
    sync::{Arc, Mutex, OnceLock},
};

use aws_config::{BehaviorVersion, Region};
use aws_credential_types::provider::{ProvideCredentials, error::CredentialsError};
use aws_smithy_http_client::{
    Builder as AwsHttpClientBuilder,
    tls::{self, TlsContext, TrustStore, rustls_provider::CryptoMode},
};
use aws_smithy_runtime_api::client::http::SharedHttpClient;
use base64::{Engine as _, engine::general_purpose::STANDARD as BASE64_STANDARD};

pub use aws_credential_types::Credentials as AwsCredentials;

mod refresh;
use refresh::CredentialCache;

/// Credential resolution error returned by [`resolve_credentials`].
#[derive(Debug, thiserror::Error)]
pub enum BedrockCredentialError {
    #[error("resolving AWS credentials from the provider chain: {0}")]
    Resolve(String),
}

/// Typed credential resolution error returned by [`BedrockCredentialProvider`].
#[derive(Debug, Clone, thiserror::Error)]
pub enum BedrockCredentialProviderError {
    #[error("AWS credential configuration: {0}")]
    Configuration(String),
    #[error("AWS credential authentication: {0}")]
    Authentication(String),
    #[error("temporary AWS credential failure: {0}")]
    Transient(String),
}

impl From<CredentialsError> for BedrockCredentialProviderError {
    fn from(error: CredentialsError) -> Self {
        let detail = agena_failure::diagnostic::format_error_chain_with_context(
            "failed to resolve AWS credentials for Amazon Bedrock",
            &error,
        );
        // A profile chain can wrap errors from its base credential providers.
        let mut cause: Option<&(dyn Error + 'static)> = Some(&error);
        while let Some(error) = cause {
            match error.downcast_ref::<CredentialsError>() {
                Some(CredentialsError::InvalidConfiguration(_)) => {
                    return Self::Configuration(detail);
                }
                Some(CredentialsError::CredentialsNotLoaded(_)) => {
                    return Self::Authentication(detail);
                }
                Some(CredentialsError::ProviderTimedOut(_)) => break,
                _ => {}
            }
            cause = error.source();
        }
        Self::Transient(detail)
    }
}

type ProviderKey = (String, Option<String>);
static PROVIDERS: OnceLock<Mutex<HashMap<ProviderKey, Arc<BedrockCredentialProvider>>>> =
    OnceLock::new();

/// Shared cache and refresh coordination for an AWS SDK credential chain.
pub struct BedrockCredentialProvider {
    key: ProviderKey,
    credentials: CredentialCache,
}

impl BedrockCredentialProvider {
    /// Get the process-wide provider for a region and optional AWS profile.
    pub fn cached(region: &str, profile: Option<&str>) -> Arc<Self> {
        let profile = profile.filter(|value| !value.trim().is_empty());
        let key = (region.to_owned(), profile.map(str::to_owned));
        PROVIDERS
            .get_or_init(Mutex::default)
            .lock()
            .expect("Bedrock provider registry poisoned")
            .entry(key.clone())
            .or_insert_with(|| {
                Arc::new(Self {
                    key,
                    credentials: CredentialCache::default(),
                })
            })
            .clone()
    }

    /// Resolve cached credentials while they are valid. A forced resolution
    /// bypasses the cache. Concurrent resolutions share an in-flight refresh.
    pub async fn resolve(
        &self,
        force_refresh: bool,
    ) -> Result<AwsCredentials, BedrockCredentialProviderError> {
        self.credentials
            .resolve(
                force_refresh,
                resolve_provider_chain(&self.key.0, self.key.1.as_deref()),
            )
            .await
    }
}

/// Resolve static credentials when configured, otherwise use the standard AWS
/// provider chain with the configured region and optional named profile.
/// Use [`BedrockCredentialProvider::resolve`] for typed errors and forced refresh.
pub async fn resolve_credentials(
    region: &str,
    profile: Option<&str>,
    static_credentials: Option<&AwsCredentials>,
) -> Result<AwsCredentials, BedrockCredentialError> {
    if let Some(credentials) = static_credentials {
        return Ok(credentials.clone());
    }

    BedrockCredentialProvider::cached(region, profile)
        .resolve(false)
        .await
        .map_err(|error| match error {
            BedrockCredentialProviderError::Configuration(detail)
            | BedrockCredentialProviderError::Authentication(detail)
            | BedrockCredentialProviderError::Transient(detail) => {
                BedrockCredentialError::Resolve(detail)
            }
        })
}

/// Construct static credentials parsed from Agena configuration values.
pub fn static_credentials(
    access_key_id: String,
    secret_access_key: String,
    session_token: Option<String>,
) -> AwsCredentials {
    AwsCredentials::new(
        access_key_id,
        secret_access_key,
        session_token,
        None,
        "agena-config",
    )
}

fn der_certificate_to_pem(der: &[u8]) -> Vec<u8> {
    let encoded = BASE64_STANDARD.encode(der);
    let mut pem = Vec::with_capacity(encoded.len() + 64);
    pem.extend_from_slice(b"-----BEGIN CERTIFICATE-----\n");
    for chunk in encoded.as_bytes().chunks(64) {
        pem.extend_from_slice(chunk);
        pem.push(b'\n');
    }
    pem.extend_from_slice(b"-----END CERTIFICATE-----\n");
    pem
}

fn aws_http_client() -> &'static SharedHttpClient {
    static HTTP_CLIENT: OnceLock<SharedHttpClient> = OnceLock::new();
    HTTP_CLIENT.get_or_init(|| {
        let mut trust_store = TrustStore::empty();
        for cert in webpki_root_certs::TLS_SERVER_ROOT_CERTS {
            trust_store.add_pem_certificate(der_certificate_to_pem(cert.as_ref()));
        }
        let tls_context = TlsContext::builder()
            .with_trust_store(trust_store)
            .build()
            .expect("static Mozilla root certificates form a valid AWS TLS context");

        AwsHttpClientBuilder::new()
            .tls_provider(tls::Provider::Rustls(CryptoMode::Ring))
            .tls_context(tls_context)
            .build_https()
    })
}

async fn resolve_provider_chain(
    region: &str,
    profile: Option<&str>,
) -> Result<AwsCredentials, BedrockCredentialProviderError> {
    // The SDK snapshots profile files when building its chain. Rebuild the
    // chain on refresh so edited profiles and manually rotated tokens take effect.
    let mut loader = aws_config::defaults(BehaviorVersion::latest())
        .http_client(aws_http_client().clone())
        .region(Region::new(region.to_owned()));
    if let Some(profile) = profile {
        loader = loader.profile_name(profile.to_owned());
    }
    let sdk_config = loader.load().await;
    let provider = sdk_config.credentials_provider().ok_or_else(|| {
        BedrockCredentialProviderError::Configuration(
            "AWS credential provider chain returned no provider".to_owned(),
        )
    })?;
    provider.provide_credentials().await.map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        pin::pin,
        task::{Context, Poll, Waker},
        time::Duration,
    };

    #[test]
    fn static_credentials_bypass_the_sdk_chain() {
        let credentials = static_credentials(
            "configured-access-key".to_owned(),
            "configured-secret".to_owned(),
            Some("configured-token".to_owned()),
        );
        let mut resolved = pin!(resolve_credentials(
            "us-east-1",
            Some("unused-profile"),
            Some(&credentials),
        ));
        let Poll::Ready(Ok(resolved)) = resolved
            .as_mut()
            .poll(&mut Context::from_waker(Waker::noop()))
        else {
            panic!("configured credentials should resolve immediately");
        };
        assert_eq!(resolved.access_key_id(), "configured-access-key");
        assert_eq!(resolved.secret_access_key(), "configured-secret");
        assert_eq!(resolved.session_token(), Some("configured-token"));
        assert_eq!(resolved.expiry(), None);
    }

    #[test]
    fn http_client_and_matching_providers_are_reused() {
        assert!(std::ptr::eq(aws_http_client(), aws_http_client()));
        let provider = BedrockCredentialProvider::cached("us-east-1", Some("test"));
        assert!(Arc::ptr_eq(
            &provider,
            &BedrockCredentialProvider::cached("us-east-1", Some("test"))
        ));
        for (region, profile) in [("us-west-2", Some("test")), ("us-east-1", None)] {
            assert!(!Arc::ptr_eq(
                &provider,
                &BedrockCredentialProvider::cached(region, profile)
            ));
        }
        assert!(Arc::ptr_eq(
            &BedrockCredentialProvider::cached("us-east-1", None),
            &BedrockCredentialProvider::cached("us-east-1", Some(" "))
        ));
    }

    #[test]
    fn sdk_errors_have_typed_categories() {
        assert!(matches!(
            BedrockCredentialProviderError::from(CredentialsError::provider_error(
                CredentialsError::invalid_configuration("invalid profile")
            )),
            BedrockCredentialProviderError::Configuration(detail) if detail.contains("invalid profile")
        ));
        assert!(matches!(
            BedrockCredentialProviderError::from(CredentialsError::not_loaded("no credentials")),
            BedrockCredentialProviderError::Authentication(detail) if detail.contains("no credentials")
        ));
        assert!(matches!(
            BedrockCredentialProviderError::from(CredentialsError::provider_timed_out(
                Duration::from_secs(3)
            )),
            BedrockCredentialProviderError::Transient(detail) if detail.contains("timed out")
        ));
    }
}
