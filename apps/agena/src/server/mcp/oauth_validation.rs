//! OAuth scope, PKCE, redirect URI, DNS/Origin/Host, and public URL validation helpers.

use super::*;

pub(super) fn normalize_scope(scope: Option<&str>) -> Result<String, OAuthRequestError> {
    let scope = scope.unwrap_or(DEFAULT_OAUTH_SCOPE);
    if scope.len() > MAX_OAUTH_SCOPE_BYTES {
        return Err(OAuthRequestError::new(
            "invalid_scope",
            "scope must be at most 512 bytes",
        ));
    }
    let scopes = scope.split_whitespace().collect::<HashSet<_>>();
    if scopes.is_empty()
        || !scopes.contains(MCP_SCOPE)
        || scopes
            .iter()
            .any(|value| *value != MCP_SCOPE && *value != OFFLINE_ACCESS_SCOPE)
    {
        Err(OAuthRequestError::new(
            "invalid_scope",
            "the agena:tools scope is required; offline_access is the only optional scope",
        ))
    } else if scopes.contains(OFFLINE_ACCESS_SCOPE) {
        Ok(DEFAULT_OAUTH_SCOPE.to_owned())
    } else {
        Ok(MCP_SCOPE.to_owned())
    }
}

pub(super) fn scope_contains(scope: &str, expected: &str) -> bool {
    scope.split_whitespace().any(|value| value == expected)
}

pub(super) fn effective_token_scope(
    requested: Option<&str>,
    granted: &str,
) -> Result<String, OAuthTokenError> {
    let Some(requested) = requested.filter(|scope| !scope.trim().is_empty()) else {
        return Ok(granted.to_owned());
    };
    normalize_scope(Some(requested))
        .ok()
        .filter(|scope| {
            scope
                .split_whitespace()
                .all(|value| scope_contains(granted, value))
        })
        .ok_or_else(|| OAuthTokenError::new("invalid_scope", "requested scope is not granted"))
}

pub(super) fn resource_matches_grant(requested: Option<&str>, granted: &str) -> bool {
    // The stored grant is still audience-bound when RFC 8707's optional
    // resource indicator is omitted. An explicit indicator must match it.
    requested
        .filter(|resource| !resource.is_empty())
        .is_none_or(|resource| resource.len() <= MAX_OAUTH_URI_BYTES && resource == granted)
}

pub(super) fn valid_pkce_challenge(challenge: &str) -> bool {
    challenge.len() == 43
        && challenge
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

pub(super) fn pkce_matches(verifier: &str, challenge: &str) -> bool {
    if !(43..=128).contains(&verifier.len()) {
        return false;
    }
    if !verifier
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~'))
        || !valid_pkce_challenge(challenge)
    {
        return false;
    }
    let digest = Sha256::digest(verifier.as_bytes());
    URL_SAFE_NO_PAD.encode(digest) == challenge
}

pub(super) fn validate_redirect_uri(value: &str) -> Result<(), String> {
    let url = Url::parse(value).map_err(|error| format!("redirect URI is invalid: {error}"))?;
    if url.scheme() != "https" && !(url.scheme() == "http" && is_loopback_host(&url)) {
        return Err("redirect URI must use HTTPS unless it targets a loopback host".to_owned());
    }
    if url.host_str().is_none() {
        return Err("redirect URI must include a host".to_owned());
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("redirect URI must not include user information".to_owned());
    }
    if url.fragment().is_some() {
        return Err("redirect URI must not include a fragment".to_owned());
    }
    if let Some(parameter) = url.query_pairs().find_map(|(key, _)| {
        matches!(
            key.as_ref(),
            "code" | "state" | "iss" | "error" | "error_description"
        )
        .then(|| key.into_owned())
    }) {
        return Err(format!(
            "redirect URI must not pre-populate the reserved OAuth query parameter `{parameter}`"
        ));
    }
    Ok(())
}

/// Whether a client id can be treated as a Client ID Metadata Document URL.
///
/// Any HTTPS origin may host the document: MCP clients that support CIMD
/// describe themselves this way, and keeping the surface to one vendor would
/// exclude every other client. Nothing about the URL is trusted on its own;
/// the fetch refuses non-public address space and the document is validated
/// against the URL it came from.
pub(super) fn is_supported_cimd_client_id(value: &str) -> bool {
    let Ok(url) = Url::parse(value.trim()) else {
        return false;
    };
    url.scheme() == "https"
        && url.host_str().is_some()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none()
        && !matches!(url.path(), "" | "/")
        && url
            .path()
            .split('/')
            .all(|segment| segment != "." && segment != "..")
}

pub(super) fn is_loopback_host(url: &Url) -> bool {
    url.host_str().is_some_and(is_loopback_host_name)
}

/// Allow public destinations and DNS routing tokens used by TUN proxies.
/// The returned addresses are pinned; the original hostname still supplies
/// TLS SNI, certificate verification and the HTTP Host header.
pub(super) async fn resolve_public_metadata_host(
    host: &str,
    port: u16,
) -> Result<Vec<std::net::SocketAddr>, String> {
    let host = host.trim_matches(['[', ']']);
    validate_metadata_destination_host(host)?;
    if let Ok(address) = host.parse::<std::net::IpAddr>() {
        return Ok(vec![std::net::SocketAddr::new(address, port)]);
    }
    let addresses = tokio::time::timeout(
        Duration::from_secs(3),
        tokio::net::lookup_host((host, port)),
    )
    .await
    .map_err(|_| format!("client metadata host {host} resolution timed out"))?
    .map_err(|error| format!("client metadata host {host} could not be resolved: {error}"))?;
    permitted_metadata_addresses(host, addresses.collect())
}

pub(super) fn validate_metadata_destination_host(host: &str) -> Result<(), String> {
    let host = host.trim_matches(['[', ']']);
    let permitted = match host.parse::<std::net::IpAddr>() {
        Ok(address) => is_public_ip(address),
        Err(_) => agena_web::network::is_public_hostname(host),
    };
    if !permitted {
        return Err(format!(
            "client metadata host {host} is not a public destination"
        ));
    }
    Ok(())
}

pub(super) fn permitted_metadata_addresses(
    host: &str,
    addresses: Vec<std::net::SocketAddr>,
) -> Result<Vec<std::net::SocketAddr>, String> {
    validate_metadata_destination_host(host)?;
    let domain_routed = agena_web::network::is_public_hostname(host);
    let permitted: Vec<_> = addresses
        .into_iter()
        .filter(|address| {
            is_public_ip(address.ip())
                || (domain_routed && agena_web::network::is_fake_ip(address.ip()))
        })
        .collect();
    if permitted.is_empty() {
        return Err(format!(
            "client metadata host {host} did not resolve to a public address or a supported TUN Fake-IP address"
        ));
    }
    Ok(permitted)
}

pub(super) fn accepts_origin_for_identity(
    origin: &str,
    fallback_resource: &str,
    configured_public: Option<&str>,
    configured_issuer: Option<&str>,
) -> bool {
    let Ok(origin) = Url::parse(origin.trim()) else {
        return false;
    };
    if !origin.username().is_empty()
        || origin.password().is_some()
        || origin.query().is_some()
        || origin.fragment().is_some()
        || origin.path() != "/"
    {
        return false;
    }
    let candidate = origin.origin().ascii_serialization();
    let effective_resource = configured_public.unwrap_or(fallback_resource);
    let mut allowed_urls = vec![effective_resource];
    if let Some(issuer) = configured_issuer {
        allowed_urls.push(issuer);
    }
    TRUSTED_MCP_CLIENT_ORIGINS.contains(&candidate.as_str())
        || allowed_urls.into_iter().any(|url| {
            Url::parse(url)
                .map(|url| url.origin().ascii_serialization() == candidate)
                .unwrap_or(false)
        })
        || (is_loopback_resource(effective_resource) && is_loopback_resource(candidate.as_str()))
}

pub(super) fn is_loopback_host_name(host: &str) -> bool {
    let host = host.trim_matches(['[', ']']).trim_end_matches('.');
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|address| address.is_loopback())
}

pub(super) fn authority_host(authority: &str) -> Option<String> {
    Url::parse(format!("http://{authority}").as_str())
        .ok()?
        .host_str()
        .map(str::to_owned)
}

pub(super) fn authority_matches_url(authority: &str, value: &str) -> bool {
    let Ok(authority_url) = Url::parse(format!("http://{authority}").as_str()) else {
        return false;
    };
    let Ok(identity_url) = Url::parse(value) else {
        return false;
    };
    if !authority_url
        .host_str()
        .zip(identity_url.host_str())
        .is_some_and(|(actual, expected)| actual.eq_ignore_ascii_case(expected))
    {
        return false;
    }
    let expected_port = identity_url.port_or_known_default();
    let actual_port = authority_url
        .port()
        .or_else(|| match identity_url.scheme() {
            "https" => Some(443),
            "http" => Some(80),
            _ => None,
        });
    actual_port == expected_port
}

pub(super) fn normalize_agena_server_url(value: &str) -> Result<String, String> {
    let value = value.trim();
    if value.is_empty() || value.len() > MAX_OAUTH_URI_BYTES {
        return Err("Agena server URL must contain between 1 and 4096 bytes".to_owned());
    }
    let explicit_scheme = value.contains("://");
    let candidate = if explicit_scheme {
        value.to_owned()
    } else {
        format!("https://{value}")
    };
    let mut url =
        Url::parse(&candidate).map_err(|error| format!("invalid Agena server URL: {error}"))?;
    if !explicit_scheme && is_loopback_host(&url) {
        url = Url::parse(&format!("http://{value}"))
            .map_err(|error| format!("invalid Agena server URL: {error}"))?;
    }
    // A pasted MCP connection URL is equivalent to the Agena home address.
    if url.path().trim_end_matches('/') == MCP_PATH {
        url.set_path("");
    }
    if !matches!(url.scheme(), "http" | "https")
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || url.path() != "/"
    {
        return Err("Agena access URL must be an HTTP(S) address without credentials, a path prefix, query, or fragment".to_owned());
    }
    let origin = url.origin().ascii_serialization();
    if !is_acceptable_oauth_origin(&origin) {
        return Err("Agena server URL must use HTTPS; HTTP is allowed only for localhost and loopback IP addresses".to_owned());
    }
    Ok(origin)
}

pub(super) fn normalize_public_mcp_url(value: &str) -> Result<String, String> {
    let mut url =
        Url::parse(value.trim()).map_err(|error| format!("invalid MCP public URL: {error}"))?;
    if url.scheme() != "https" && url.scheme() != "http" {
        return Err("MCP public URL must use http or https".to_owned());
    }
    if url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(
            "MCP public URL must contain only an HTTP(S) URL without credentials, query, or fragment"
                .to_owned(),
        );
    }
    if url
        .path()
        .split('/')
        .any(|segment| segment == "." || segment == "..")
    {
        return Err("MCP public URL path must not contain dot segments".to_owned());
    }
    let path = url.path().trim_end_matches('/').to_owned();
    if path.is_empty() || path == MCP_PATH {
        url.set_path(MCP_PATH);
    } else {
        // Secure MCP Tunnel URLs contain an OpenAI routing prefix such as
        // /v1/mcp/{tunnel_id}. That path is the externally visible resource
        // identity and must not be replaced with the local upstream /mcp.
        url.set_path(path.as_str());
    }
    Ok(url.to_string().trim_end_matches('/').to_owned())
}

pub(super) fn normalize_oauth_issuer_url(value: &str) -> Result<String, String> {
    let mut url = Url::parse(value.trim())
        .map_err(|error| format!("invalid MCP OAuth issuer URL: {error}"))?;
    if url.scheme() != "https" && url.scheme() != "http" {
        return Err("MCP OAuth issuer URL must use http or https".to_owned());
    }
    if url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(
            "MCP OAuth issuer URL must contain only an HTTP(S) URL without credentials, query, or fragment"
                .to_owned(),
        );
    }
    if !matches!(url.path(), "" | "/") {
        return Err(
            "Agena-managed OAuth issuer URL must be an origin without a path (for example https://agena.example.com)"
                .to_owned(),
        );
    }
    // Agena's embedded authorization endpoints are served at root paths such
    // as /oauth/authorize and /oauth/token. Canonicalize the issuer to the
    // origin so discovery can never advertise an unreachable path-prefixed
    // endpoint.
    url.set_path("");
    Ok(url.to_string().trim_end_matches('/').to_owned())
}

pub(super) fn is_https_resource(value: &str) -> bool {
    Url::parse(value)
        .map(|url| url.scheme().eq_ignore_ascii_case("https"))
        .unwrap_or(false)
}

/// Whether a URL is a plain-HTTP URL on a loopback host.
///
/// A local `agena server` cannot serve HTTPS, so its own listener-local identity
/// is allowed to stay on loopback HTTP. Everything reachable from another host
/// must still be HTTPS, which is what `is_acceptable_oauth_origin` enforces.
pub(super) fn is_loopback_resource(value: &str) -> bool {
    Url::parse(value)
        .map(|url| url.scheme().eq_ignore_ascii_case("http") && is_loopback_host(&url))
        .unwrap_or(false)
}

pub(super) fn is_acceptable_oauth_origin(value: &str) -> bool {
    is_https_resource(value) || is_loopback_resource(value)
}

pub(super) fn validate_managed_oauth_identity(
    resource: &str,
    configured_issuer: Option<&str>,
) -> Result<String, String> {
    if !is_acceptable_oauth_origin(resource) {
        return Err(
            "MCP OAuth requires a canonical remote HTTPS resource URL (for example https://agena.example.com/mcp); only loopback HTTP is accepted without TLS"
                .to_owned(),
        );
    }
    if resource_has_nonstandard_path(resource) && configured_issuer.is_none() {
        return Err(
            "A routed MCP resource URL requires an explicit browser-reachable OAuth issuer origin because Agena cannot derive the authorization-server host from that routed path"
                .to_owned(),
        );
    }
    let issuer = configured_issuer
        .map(str::to_owned)
        .unwrap_or_else(|| issuer_for_resource(resource));
    if !is_acceptable_oauth_origin(issuer.as_str()) {
        return Err(
            "MCP OAuth requires a canonical HTTPS issuer origin (for example https://agena.example.com); only loopback HTTP is accepted without TLS"
                .to_owned(),
        );
    }
    Ok(issuer)
}

pub(super) fn issuer_for_resource(resource: &str) -> String {
    Url::parse(resource)
        .map(|url| url.origin().ascii_serialization())
        .unwrap_or_else(|_| resource.trim_end_matches('/').to_owned())
}

pub(super) fn resource_has_nonstandard_path(resource: &str) -> bool {
    Url::parse(resource)
        .map(|url| url.path().trim_end_matches('/') != MCP_PATH)
        .unwrap_or(true)
}

/// RFC 9728 inserts the protected-resource well-known suffix before the
/// resource path. For example `https://example.test/public/mcp` maps to
/// `https://example.test/.well-known/oauth-protected-resource/public/mcp`.
pub(super) fn protected_resource_metadata_url(resource: &str) -> String {
    let Ok(mut url) = Url::parse(resource) else {
        return append_public_endpoint(resource, "/.well-known/oauth-protected-resource");
    };
    let resource_path = url.path().trim_matches('/');
    let path = if resource_path.is_empty() {
        "/.well-known/oauth-protected-resource".to_owned()
    } else {
        format!("/.well-known/oauth-protected-resource/{resource_path}")
    };
    url.set_path(path.as_str());
    url.set_query(None);
    url.set_fragment(None);
    url.to_string().trim_end_matches('/').to_owned()
}

/// RFC 8414 applies the same well-known insertion rule to authorization-server
/// issuers with a path component.
pub(super) fn authorization_server_metadata_url(issuer: &str) -> String {
    let Ok(mut url) = Url::parse(issuer) else {
        return append_public_endpoint(issuer, "/.well-known/oauth-authorization-server");
    };
    let issuer_path = url.path().trim_matches('/');
    let path = if issuer_path.is_empty() {
        "/.well-known/oauth-authorization-server".to_owned()
    } else {
        format!("/.well-known/oauth-authorization-server/{issuer_path}")
    };
    url.set_path(path.as_str());
    url.set_query(None);
    url.set_fragment(None);
    url.to_string().trim_end_matches('/').to_owned()
}

pub(super) fn append_public_endpoint(base: &str, suffix: &str) -> String {
    format!(
        "{}/{}",
        base.trim_end_matches('/'),
        suffix.trim_start_matches('/')
    )
}

pub(super) fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let mut parts = value.split_whitespace();
    if !parts.next()?.eq_ignore_ascii_case("bearer") {
        return None;
    }
    let token = parts.next()?.trim();
    if token.is_empty() || parts.next().is_some() {
        return None;
    }
    Some(token.to_owned())
}

pub(super) fn unix_timestamp() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

pub(super) fn html_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}
