use std::collections::BTreeMap;

use agena_provider::{AuthMethodId, AuthResolveReason};
use agena_runtime_provider::{ManagedCredential, ResolvedAuthMaterial};

use crate::ProviderError;

use super::utils;

pub(crate) fn is_generic_key(method: &AuthMethodId) -> bool {
    matches!(
        method.as_ref(),
        agena_provider::CORE_API_KEY | agena_provider::BUILTIN_CLINE
    )
}

pub(crate) fn bearer_value(auth: &ResolvedAuthMaterial) -> Option<&str> {
    auth.headers
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case("authorization"))
        .and_then(|(_, value)| value.strip_prefix("Bearer "))
}

pub(crate) fn render_key_header(auth: &mut ResolvedAuthMaterial, name: &str, scheme: Option<&str>) {
    if let Some(key) = bearer_value(auth) {
        let value = utils::auth_header_value(scheme, key);
        auth.headers
            .retain(|name, _| !name.eq_ignore_ascii_case("authorization"));
        auth.headers.insert(name.to_ascii_lowercase(), value);
    }
}

pub(crate) fn apply_query(url: &mut url::Url, params: &BTreeMap<String, String>) {
    if params.is_empty() {
        return;
    }
    let retained: Vec<_> = url
        .query_pairs()
        .into_owned()
        .filter(|(key, _)| !params.contains_key(key))
        .collect();
    url.query_pairs_mut()
        .clear()
        .extend_pairs(retained)
        .extend_pairs(params);
}

pub(crate) fn insert_auth_headers(
    headers: &mut http::HeaderMap,
    auth: BTreeMap<String, String>,
) -> Result<(), ProviderError> {
    for (name, value) in auth {
        let name = http::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| ProviderError::Config("invalid provider auth header name".into()))?;
        let mut value = http::HeaderValue::from_str(&value).map_err(|_| {
            ProviderError::Config(format!("invalid value for provider auth header {name}"))
        })?;
        value.set_sensitive(true);
        headers.insert(name, value);
    }
    Ok(())
}

#[derive(Clone, Copy)]
pub(super) enum KeyPlacement<'a> {
    Header(&'a str, Option<&'a str>),
    Query(&'a str),
}

impl KeyPlacement<'_> {
    pub(super) fn apply(self, auth: &mut ResolvedAuthMaterial) {
        match self {
            Self::Header(name, scheme) => render_key_header(auth, name, scheme),
            Self::Query(name) => {
                if let Some(key) = bearer_value(auth).map(str::to_owned) {
                    auth.headers
                        .retain(|name, _| !name.eq_ignore_ascii_case("authorization"));
                    auth.query_params.insert(name.to_owned(), key);
                }
            }
        }
    }
}

/// Key methods emit canonical Authorization. The transport renders their key
/// for the selected protocol. Other methods own their complete on-wire auth.
pub(super) async fn send<F>(
    provider: &str,
    credential: &ManagedCredential,
    key_placement: KeyPlacement<'_>,
    protected: &[&str],
    build: F,
) -> Result<reqwest::Response, ProviderError>
where
    F: FnMut(Option<&str>) -> Result<reqwest::RequestBuilder, ProviderError>,
{
    send_with_bearer_fallback(provider, credential, key_placement, false, protected, build).await
}

/// Like [`send`], but when a generic API key placed in a vendor-specific header
/// (such as `x-api-key` or `x-goog-api-key`) is rejected with HTTP 401/403 on a
/// third-party gateway, replays once with `Authorization: Bearer <key>`.
pub(super) async fn send_with_bearer_fallback<'p, F>(
    provider: &str,
    credential: &ManagedCredential,
    key_placement: KeyPlacement<'_>,
    allow_bearer_fallback: bool,
    protected: &[&'p str],
    mut build: F,
) -> Result<reqwest::Response, ProviderError>
where
    F: FnMut(Option<&str>) -> Result<reqwest::RequestBuilder, ProviderError>,
{
    if is_generic_key(credential.method_id()) {
        let resolved = credential
            .resolve_auth(false, AuthResolveReason::Initial)
            .await?;
        let can_fallback = allow_bearer_fallback
            && bearer_value(&resolved).is_some()
            && !matches!(
                key_placement,
                KeyPlacement::Header(name, Some(scheme))
                    if name.eq_ignore_ascii_case("authorization")
                        && scheme.eq_ignore_ascii_case("bearer")
            );
        let build_attempt = |mut auth: ResolvedAuthMaterial,
                             placement: KeyPlacement<'_>,
                             extra_protected: Option<&'p str>,
                             build: &mut F| {
            let request = build(auth.endpoint_override.as_deref())?;
            placement.apply(&mut auth);
            let (client, request) = request.build_split();
            let mut request = request?;
            insert_auth_headers(request.headers_mut(), auth.headers)?;
            apply_query(request.url_mut(), &auth.query_params);
            let mut protected_names: Vec<&'p str> = protected.to_vec();
            if let Some(extra) = extra_protected
                && !protected_names
                    .iter()
                    .any(|name| name.eq_ignore_ascii_case(extra))
            {
                protected_names.push(extra);
            }
            Ok::<_, ProviderError>((
                reqwest::RequestBuilder::from_parts(client, request),
                protected_names,
            ))
        };
        let (primary_builder, primary_protected) =
            build_attempt(resolved.clone(), key_placement, None, &mut build)?;
        let response = utils::send_request_builder_with_protected(
            provider,
            primary_builder,
            &primary_protected,
        )
        .await?;
        if can_fallback
            && matches!(
                response.status(),
                http::StatusCode::UNAUTHORIZED | http::StatusCode::FORBIDDEN
            )
        {
            drop(response);
            let (fallback_builder, fallback_protected) = build_attempt(
                resolved,
                KeyPlacement::Header("authorization", Some("Bearer")),
                Some("authorization"),
                &mut build,
            )?;
            return utils::send_request_builder_with_protected(
                provider,
                fallback_builder,
                &fallback_protected,
            )
            .await;
        }
        return Ok(response);
    }
    utils::send_with_auth_replay(provider, credential, protected, build).await
}

pub(super) async fn apply_signature(
    credential: &ManagedCredential,
    method: &str,
    url: &str,
    headers: &mut http::HeaderMap,
    body: &[u8],
    force_refresh: bool,
) -> Result<(), ProviderError> {
    use sha2::{Digest, Sha256};

    if !credential.supports_request_signing() {
        return Ok(());
    }
    let canonical = headers
        .iter()
        .map(|(name, value)| {
            value
                .to_str()
                .map(|value| (name.as_str().to_owned(), value.to_owned()))
                .map_err(|_| ProviderError::Config("request signing requires text headers".into()))
        })
        .collect::<Result<_, _>>()?;
    let digest = hex::encode(Sha256::digest(body));
    let signed = credential
        .sign_request(method, url, canonical, &digest, force_refresh)
        .await?;
    for name in signed.remove_headers {
        let name = http::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| ProviderError::Config("invalid provider signature header name".into()))?;
        headers.remove(name);
    }
    insert_auth_headers(headers, signed.set_headers)
}

/// An auth override replaces the root. Preserve the route's protocol prefix
/// without adding it twice when the method returns a versioned endpoint.
pub(crate) fn protocol_base(root: &str, prefix: &str) -> Result<String, ProviderError> {
    let prefix = prefix.trim_matches('/');
    let mut url = url::Url::parse(root.trim())
        .map_err(|_| ProviderError::Config("invalid provider endpoint".into()))?;
    if !matches!(url.scheme(), "http" | "https")
        || !url.has_host()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(ProviderError::Config(
            "provider endpoint requires an HTTP(S) origin".into(),
        ));
    }
    url.set_fragment(None);
    if url.path() != "/" && url.path().ends_with('/') {
        let path = url.path().trim_end_matches('/').to_owned();
        url.set_path(&path);
    }
    if !prefix.is_empty()
        && !url
            .path()
            .trim_end_matches('/')
            .strip_suffix(prefix)
            .is_some_and(|root| root.ends_with('/'))
    {
        utils::append_url_path_segments(&mut url, prefix)?;
    }
    Ok(url.into())
}

pub(crate) fn routed_base(
    configured: &str,
    protocol_path: &str,
    endpoint_override: Option<&str>,
) -> Result<String, ProviderError> {
    match endpoint_override {
        Some(root) => protocol_base(root, protocol_path),
        None if configured.is_empty() => Err(ProviderError::Config(
            "the provider has no configured or auth-resolved endpoint".into(),
        )),
        None => Ok(configured.to_owned()),
    }
}

pub(super) async fn plugin_models(
    credential: &ManagedCredential,
    protocol: &str,
    base: &str,
    protocol_path: &str,
) -> Result<Option<Vec<agena_domain::Model>>, ProviderError> {
    if !credential.descriptor().supports_model_discovery {
        return Ok(None);
    }
    let auth = credential
        .resolve_auth(false, AuthResolveReason::Initial)
        .await?;
    let resolved = if base.is_empty() && auth.endpoint_override.is_none() {
        None
    } else {
        Some(routed_base(
            base,
            protocol_path,
            auth.endpoint_override.as_deref(),
        )?)
    };
    credential
        .discover_models(protocol, resolved.as_deref())
        .await
        .map(Some)
}
