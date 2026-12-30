//! CIMD client metadata discovery/validation and OAuth Dynamic Client Registration.

use super::*;

#[derive(Debug, Clone, Deserialize)]
pub(super) struct CimdClientMetadata {
    pub(super) client_id: Option<String>,
    pub(super) redirect_uris: Vec<String>,
    #[serde(default)]
    pub(super) client_name: Option<String>,
    #[serde(default)]
    pub(super) token_endpoint_auth_method: Option<String>,
    #[serde(default)]
    pub(super) token_endpoint_auth_methods_supported: Option<Vec<String>>,
    #[serde(default)]
    pub(super) grant_types: Option<Vec<String>>,
    #[serde(default)]
    pub(super) response_types: Option<Vec<String>>,
}

#[derive(Debug, Clone)]
pub(super) struct CachedCimdClient {
    pub(super) metadata: CimdClientMetadata,
    pub(super) expires_at: Instant,
}

pub(super) fn client_metadata_supports_none(
    singular: Option<&str>,
    plural: Option<&[String]>,
) -> bool {
    // ChatGPT's production CIMD currently publishes a plural capability set
    // containing both `none` and `private_key_jwt`, while the singular field
    // prefers `private_key_jwt`. The plural field is authoritative for
    // capability intersection: Agena may select `none` because its token
    // endpoint advertises and implements that public-client method.
    match plural {
        Some(methods) => methods.iter().any(|method| method == "none"),
        None => singular == Some("none"),
    }
}

pub(super) fn client_metadata_supports_grants(grants: Option<&[String]>) -> bool {
    // A CIMD describes everything the client can do with any server, so it
    // may list grant types this server does not implement. The token endpoint
    // independently rejects unsupported grant types.
    grants.is_none_or(|values| values.iter().any(|value| value == "authorization_code"))
}

pub(super) fn client_metadata_supports_code_response(response_types: Option<&[String]>) -> bool {
    response_types.is_none_or(|values| values.iter().any(|value| value == "code"))
}

pub(super) async fn fetch_cimd_document(client_id: &str) -> Result<CimdClientMetadata, String> {
    if !is_supported_cimd_client_id(client_id) {
        return Err("client id is not a usable metadata document URL".to_owned());
    }
    let metadata_url = Url::parse(client_id.trim())
        .map_err(|error| format!("client metadata URL is invalid: {error}"))?;
    let host = metadata_url
        .host_str()
        .ok_or_else(|| "client metadata URL must include a host".to_owned())?;
    validate_metadata_destination_host(host)?;
    // Use the same proxy selection as ordinary Web requests, including
    // NO_PROXY. A CONNECT/SOCKS remote-DNS proxy resolves the destination;
    // local DNS answers are neither used nor authoritative for that route.
    let mut route = agena_web::WebHttpRoute::for_url(&metadata_url, None)
        .map_err(|error| format!("select the client metadata network route: {error}"))?;
    if !route.remote_dns() {
        let addresses =
            resolve_public_metadata_host(host, metadata_url.port_or_known_default().unwrap_or(443))
                .await?;
        route = route.with_addresses(addresses);
    }
    let client = route
        .apply(
            reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(5))
                .timeout(Duration::from_secs(10)),
            &metadata_url,
        )
        .build()
        .map_err(|error| {
            agena_failure::diagnostic::format_error_chain_with_context(
                "build the CIMD metadata HTTP client",
                &error,
            )
        })?;
    let response = client
        .get(client_id)
        .header(header::ACCEPT, "application/json")
        .send()
        .await
        .map_err(|error| {
            agena_failure::diagnostic::format_error_chain_with_context(
                "fetch the CIMD metadata document",
                &error,
            )
        })?;
    if !response.status().is_success() {
        return Err(format!(
            "CIMD metadata endpoint returned HTTP {}",
            response.status()
        ));
    }
    if let Some(value) = response.headers().get(header::CONTENT_TYPE) {
        let value = value.to_str().map_err(|error| {
            agena_failure::diagnostic::format_error_chain_with_context(
                "decode the CIMD metadata Content-Type header",
                &error,
            )
        })?;
        let media_type = value.split(';').next().unwrap_or_default().trim();
        if !media_type.eq_ignore_ascii_case("application/json") && !media_type.ends_with("+json") {
            return Err(format!(
                "CIMD metadata endpoint returned unsupported Content-Type {value:?}"
            ));
        }
    }
    if response
        .content_length()
        .is_some_and(|length| length > MAX_CIMD_DOCUMENT_BYTES as u64)
    {
        return Err(format!(
            "CIMD metadata document exceeded the {MAX_CIMD_DOCUMENT_BYTES}-byte limit"
        ));
    }

    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            agena_failure::diagnostic::format_error_chain_with_context(
                "read the CIMD metadata response body",
                &error,
            )
        })?;
        if body.len().saturating_add(chunk.len()) > MAX_CIMD_DOCUMENT_BYTES {
            return Err(format!(
                "CIMD metadata document exceeded the {MAX_CIMD_DOCUMENT_BYTES}-byte limit while streaming"
            ));
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice::<CimdClientMetadata>(&body).map_err(|error| {
        agena_failure::diagnostic::format_error_chain_with_context(
            "decode the CIMD metadata document",
            &error,
        )
    })
}

pub(super) fn validate_cimd_document(
    client_id: &str,
    metadata: &CimdClientMetadata,
) -> Result<(), String> {
    if metadata.client_id.as_deref() != Some(client_id) {
        return Err("CIMD document client_id did not match its metadata URL".to_owned());
    }
    if metadata.redirect_uris.is_empty() || metadata.redirect_uris.len() > 16 {
        return Err("CIMD document must declare between 1 and 16 redirect URIs".to_owned());
    }
    if metadata
        .client_name
        .as_deref()
        .is_some_and(|name| name.trim().is_empty() || name.len() > MAX_OAUTH_LABEL_BYTES)
    {
        return Err("CIMD document client_name is empty or too long".to_owned());
    }
    for (index, redirect_uri) in metadata.redirect_uris.iter().enumerate() {
        if redirect_uri.len() > MAX_OAUTH_URI_BYTES {
            return Err(format!(
                "CIMD redirect URI {index} exceeds the length limit"
            ));
        }
        if let Err(error) = validate_redirect_uri(redirect_uri) {
            return Err(format!("CIMD redirect URI {index} is not allowed: {error}"));
        }
    }
    if !client_metadata_supports_none(
        metadata.token_endpoint_auth_method.as_deref(),
        metadata.token_endpoint_auth_methods_supported.as_deref(),
    ) {
        return Err("CIMD document does not support token endpoint auth method none".to_owned());
    }
    if !client_metadata_supports_grants(metadata.grant_types.as_deref()) {
        return Err("CIMD document does not support the required OAuth grant types".to_owned());
    }
    if !client_metadata_supports_code_response(metadata.response_types.as_deref()) {
        return Err("CIMD document does not support the OAuth code response type".to_owned());
    }
    Ok(())
}

pub(super) async fn load_cimd_client(
    state: &McpServerState,
    client_id: &str,
) -> Result<CimdClientMetadata, String> {
    if !is_supported_cimd_client_id(client_id) {
        return Err("CIMD client id is outside the supported metadata namespace".to_owned());
    }
    let now = Instant::now();
    state
        .oauth
        .cimd_clients
        .retain(|_, cached| cached.expires_at > now);
    if let Some(cached) = state.oauth.cimd_clients.get(client_id) {
        return Ok(cached.metadata.clone());
    }

    // Serialize cache misses so repeated authorization requests for one client
    // cannot fan out into duplicate public fetches, and cap arbitrary callback
    // IDs so the unauthenticated authorization endpoint cannot grow memory
    // without bound.
    let _fetch_guard = state.oauth.cimd_fetch_lock.lock().await;
    let now = Instant::now();
    state
        .oauth
        .cimd_clients
        .retain(|_, cached| cached.expires_at > now);
    if let Some(cached) = state.oauth.cimd_clients.get(client_id) {
        return Ok(cached.metadata.clone());
    }
    if state.oauth.cimd_clients.len() >= MAX_CACHED_CIMD_CLIENTS {
        return Err("CIMD metadata cache capacity has been reached".to_owned());
    }

    let metadata = fetch_cimd_document(client_id).await?;
    validate_cimd_document(client_id, &metadata)?;
    state.oauth.cimd_clients.insert(
        client_id.to_owned(),
        CachedCimdClient {
            metadata: metadata.clone(),
            expires_at: Instant::now() + CIMD_CACHE_TTL,
        },
    );
    Ok(metadata)
}

// ---------------------------------------------------------------------------
// Authorization code + PKCE
// ---------------------------------------------------------------------------

/// One dynamically registered OAuth client (RFC 7591).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct RegisteredClient {
    pub(super) client_id: String,
    #[serde(default)]
    pub(super) client_name: Option<String>,
    pub(super) redirect_uris: Vec<String>,
    pub(super) created_at: u64,
}

#[derive(Debug, Deserialize)]
pub(super) struct RegisterClientRequest {
    pub(super) redirect_uris: Vec<String>,
    #[serde(default)]
    pub(super) client_name: Option<String>,
    #[serde(default)]
    pub(super) token_endpoint_auth_method: Option<String>,
    #[serde(default)]
    pub(super) grant_types: Option<Vec<String>>,
    #[serde(default)]
    pub(super) response_types: Option<Vec<String>>,
}

#[derive(Debug, Serialize)]
pub(super) struct RegisterClientResponse {
    pub(super) client_id: String,
    pub(super) client_id_issued_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) client_name: Option<String>,
    pub(super) redirect_uris: Vec<String>,
    pub(super) token_endpoint_auth_method: &'static str,
    pub(super) grant_types: Vec<String>,
    pub(super) response_types: Vec<String>,
    pub(super) scope: String,
}

/// Register a public OAuth client, the way MCP clients that do not publish a
/// client metadata document expect to start.
///
/// Agena only issues public clients: the token endpoint accepts
/// `token_endpoint_auth_method=none` with PKCE, so no client secret is minted,
/// stored, or rotated. Registrations are capped and the oldest is evicted, which
/// keeps an unauthenticated endpoint from growing state without bound.
pub(super) async fn register_client(
    State(state): State<Arc<McpServerState>>,
    request: Result<Json<RegisterClientRequest>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let _control_guard = state.control.update_lock.lock().await;
    if !state.is_enabled() {
        return mcp_auth_disabled();
    }
    let Json(request) = match request {
        Ok(request) => request,
        Err(error) => {
            tracing::debug!(
                target: "agena::server::mcp",
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "decode the OAuth client registration body",
                    &error,
                ),
                "rejecting malformed OAuth client registration"
            );
            return registration_error(
                StatusCode::BAD_REQUEST,
                "invalid_client_metadata",
                "the registration body must be a JSON object",
            );
        }
    };

    if request.redirect_uris.is_empty() || request.redirect_uris.len() > 16 {
        return registration_error(
            StatusCode::BAD_REQUEST,
            "invalid_redirect_uri",
            "redirect_uris must contain between 1 and 16 URIs",
        );
    }
    let mut redirect_uris = Vec::with_capacity(request.redirect_uris.len());
    for uri in &request.redirect_uris {
        if uri.len() > MAX_OAUTH_URI_BYTES {
            return registration_error(
                StatusCode::BAD_REQUEST,
                "invalid_redirect_uri",
                "a redirect URI exceeds the length limit",
            );
        }
        if let Err(error) = validate_redirect_uri(uri.as_str()) {
            return registration_error(StatusCode::BAD_REQUEST, "invalid_redirect_uri", error);
        }
        redirect_uris.push(uri.clone());
    }

    if request
        .token_endpoint_auth_method
        .as_deref()
        .is_some_and(|method| method != "none")
    {
        return registration_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "only token_endpoint_auth_method=none is supported",
        );
    }
    let grant_types = match request.grant_types {
        None => vec!["authorization_code".to_owned(), "refresh_token".to_owned()],
        Some(values)
            if !values.is_empty()
                && values.iter().all(|value| {
                    matches!(value.as_str(), "authorization_code" | "refresh_token")
                }) =>
        {
            values
        }
        Some(_) => {
            return registration_error(
                StatusCode::BAD_REQUEST,
                "invalid_client_metadata",
                "grant_types must be a non-empty subset of authorization_code and refresh_token",
            );
        }
    };
    let response_types = match request.response_types {
        None => vec!["code".to_owned()],
        Some(values) if !values.is_empty() && values.iter().all(|value| value == "code") => values,
        Some(_) => {
            return registration_error(
                StatusCode::BAD_REQUEST,
                "invalid_client_metadata",
                "response_types must be a non-empty subset of code",
            );
        }
    };
    let client_name = request.client_name.filter(|name| !name.trim().is_empty());
    if client_name
        .as_deref()
        .is_some_and(|name| name.len() > MAX_OAUTH_LABEL_BYTES)
    {
        return registration_error(
            StatusCode::BAD_REQUEST,
            "invalid_client_metadata",
            "client_name is too long",
        );
    }

    let _registration_guard = state.oauth.registration_lock.lock().await;
    let evicted = if state.oauth.registered_clients.len() >= MAX_REGISTERED_CLIENTS {
        let now_unix = unix_timestamp();
        let active_clients: HashSet<String> = state
            .oauth
            .refresh_tokens
            .iter()
            .filter(|entry| !entry.revoked && entry.expires_at > now_unix)
            .map(|entry| entry.client_id.clone())
            .collect();
        let oldest_inactive = state
            .oauth
            .registered_clients
            .iter()
            .filter(|entry| !active_clients.contains(entry.key()))
            .min_by_key(|entry| entry.value().created_at)
            .map(|entry| entry.key().clone());
        let Some(oldest) = oldest_inactive else {
            return registration_error(
                StatusCode::TOO_MANY_REQUESTS,
                "temporarily_unavailable",
                "the authorization server has reached its active client registration limit",
            );
        };
        state.oauth.registered_clients.remove(oldest.as_str())
    } else {
        None
    };

    let client_id = crate::server::issue_token();
    let created_at = unix_timestamp();
    state.oauth.registered_clients.insert(
        client_id.clone(),
        RegisteredClient {
            client_id: client_id.clone(),
            client_name: client_name.clone(),
            redirect_uris: redirect_uris.clone(),
            created_at,
        },
    );
    if let Err(error) = state.oauth.persist().await {
        state.oauth.registered_clients.remove(client_id.as_str());
        if let Some((old_id, old_client)) = evicted {
            state.oauth.registered_clients.insert(old_id, old_client);
        }
        tracing::error!(
            diagnostic = %error,
            "OAuth client registration could not be persisted"
        );
        return registration_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "the authorization server could not persist the client registration",
        );
    }

    json_no_store(
        StatusCode::CREATED,
        RegisterClientResponse {
            client_id,
            client_id_issued_at: created_at,
            client_name,
            redirect_uris,
            token_endpoint_auth_method: "none",
            grant_types,
            response_types,
            scope: DEFAULT_OAUTH_SCOPE.to_owned(),
        },
    )
}

pub(super) fn registration_error(
    status: StatusCode,
    error: &'static str,
    description: impl Into<String>,
) -> Response {
    json_no_store(
        status,
        serde_json::json!({
            "error": error,
            "error_description": description.into(),
        }),
    )
}
