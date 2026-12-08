//! Authentication state, local-server detection, and bounded response helpers.

use std::sync::{RwLock, atomic::Ordering};

use portable_atomic::AtomicU64;
use secrecy::SecretString;

use crate::error::ClientError;

pub(super) fn is_local_server(url: &url::Url) -> bool {
    match url.host() {
        Some(url::Host::Ipv4(ip)) => ip.is_loopback() || ip.is_unspecified(),
        Some(url::Host::Ipv6(ip)) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.to_ipv4_mapped().is_some_and(|ip| ip.is_loopback())
        }
        Some(url::Host::Domain(host)) => {
            let host = host.trim_end_matches('.');
            host == "localhost" || host.ends_with(".localhost")
        }
        None => false,
    }
}

pub(super) fn response_json(
    bytes: &[u8],
    status: reqwest::StatusCode,
    context: &str,
) -> Result<serde_json::Value, ClientError> {
    if bytes.iter().all(u8::is_ascii_whitespace) {
        return Err(ClientError::Protocol(format!(
            "{context} returned an empty response (HTTP {status}); expected JSON; check the server URL and proxy settings"
        )));
    }
    serde_json::from_slice(bytes).map_err(|error| {
        ClientError::Protocol(format!(
            "{context} returned invalid JSON (HTTP {status}): {error}"
        ))
    })
}

#[derive(Default)]
pub(super) struct ClientAuthentication {
    /// Retained only for password-authenticated long-lived clients. It never
    /// enters endpoint discovery, DTOs, request diagnostics, or Debug output.
    pub(super) password: Option<SecretString>,
    bearer: RwLock<Option<reqwest::header::HeaderValue>>,
    pub(super) generation: AtomicU64,
    pub(super) refresh: tokio::sync::Mutex<()>,
}

impl ClientAuthentication {
    pub(super) fn anonymous() -> Self {
        Self::default()
    }

    pub(super) fn static_bearer(token: &str) -> Result<Self, ClientError> {
        Ok(Self {
            password: None,
            bearer: RwLock::new(Some(bearer_header(token)?)),
            generation: AtomicU64::new(1),
            refresh: tokio::sync::Mutex::new(()),
        })
    }

    pub(super) fn password_session(password: &str, token: &str) -> Result<Self, ClientError> {
        let password = password.trim();
        if password.is_empty() {
            return Err(ClientError::Protocol(
                "server password must not be empty".to_owned(),
            ));
        }
        Ok(Self {
            password: Some(SecretString::from(password.to_owned())),
            bearer: RwLock::new(Some(bearer_header(token)?)),
            generation: AtomicU64::new(1),
            refresh: tokio::sync::Mutex::new(()),
        })
    }

    pub(super) fn bearer(&self) -> Option<reqwest::header::HeaderValue> {
        self.bearer
            .read()
            .expect("server bearer lock poisoned")
            .clone()
    }

    pub(super) fn replace_bearer(&self, token: &str) -> Result<(), ClientError> {
        let token = bearer_header(token)?;
        *self.bearer.write().expect("server bearer lock poisoned") = Some(token);
        self.generation.fetch_add(1, Ordering::Release);
        Ok(())
    }

    pub(super) fn kind(&self) -> &'static str {
        if self.password.is_some() {
            "password-refreshable"
        } else if self.bearer().is_some() {
            "static-bearer"
        } else {
            "anonymous"
        }
    }
}

pub(super) fn bearer_header(token: &str) -> Result<reqwest::header::HeaderValue, ClientError> {
    let token = token.trim();
    if token.is_empty() {
        return Err(ClientError::Protocol(
            "server bearer token must not be empty".to_owned(),
        ));
    }
    let mut authorization = reqwest::header::HeaderValue::from_str(&format!("Bearer {token}"))
        .map_err(|_| {
            ClientError::Protocol(
                "server bearer token contains invalid header characters".to_owned(),
            )
        })?;
    authorization.set_sensitive(true);
    Ok(authorization)
}

pub(super) async fn read_response_text_bounded(
    mut response: reqwest::Response,
    max_bytes: usize,
    context: &str,
) -> Result<String, ClientError> {
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes as u64)
    {
        return Err(ClientError::Protocol(format!(
            "{context} exceeds the {max_bytes}-byte limit"
        )));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            return Err(ClientError::Protocol(format!(
                "{context} exceeds the {max_bytes}-byte limit"
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    String::from_utf8(bytes)
        .map_err(|_| ClientError::Protocol(format!("{context} is not UTF-8 text")))
}
