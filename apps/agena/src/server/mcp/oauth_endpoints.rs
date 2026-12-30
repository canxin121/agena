//! MCP OAuth metadata, JWKS, authorization, token, revocation, and bearer-auth handlers.

use super::*;

// ---------------------------------------------------------------------------
// OAuth resource metadata and authorization server metadata
// ---------------------------------------------------------------------------

#[derive(Debug, Serialize)]
pub(super) struct ProtectedResourceMetadata {
    pub(super) resource: String,
    pub(super) authorization_servers: Vec<String>,
    pub(super) scopes_supported: Vec<String>,
    pub(super) bearer_methods_supported: Vec<String>,
}

#[derive(Debug, Serialize)]
pub(super) struct AuthorizationServerMetadata {
    pub(super) issuer: String,
    pub(super) authorization_endpoint: String,
    pub(super) token_endpoint: String,
    pub(super) registration_endpoint: String,
    pub(super) revocation_endpoint: String,
    pub(super) revocation_endpoint_auth_methods_supported: Vec<String>,
    pub(super) client_id_metadata_document_supported: bool,
    pub(super) authorization_response_iss_parameter_supported: bool,
    pub(super) token_endpoint_auth_methods_supported: Vec<String>,
    pub(super) code_challenge_methods_supported: Vec<String>,
    pub(super) scopes_supported: Vec<String>,
    pub(super) response_types_supported: Vec<String>,
    pub(super) grant_types_supported: Vec<String>,
    pub(super) jwks_uri: String,
}

pub(super) async fn protected_resource_metadata(
    State(state): State<Arc<McpServerState>>,
    headers: HeaderMap,
) -> Response {
    let resource = state.public_resource(&headers);
    let issuer = state.issuer_for_headers(&headers);
    json_no_store(
        StatusCode::OK,
        ProtectedResourceMetadata {
            authorization_servers: vec![issuer],
            resource,
            scopes_supported: vec![MCP_SCOPE.to_owned(), OFFLINE_ACCESS_SCOPE.to_owned()],
            bearer_methods_supported: vec!["header".to_owned()],
        },
    )
}

pub(super) async fn authorization_server_metadata(
    State(state): State<Arc<McpServerState>>,
    headers: HeaderMap,
) -> Response {
    let issuer = state.issuer_for_headers(&headers);
    json_no_store(
        StatusCode::OK,
        AuthorizationServerMetadata {
            authorization_endpoint: append_public_endpoint(&issuer, "/oauth/authorize"),
            authorization_response_iss_parameter_supported: true,
            client_id_metadata_document_supported: true,
            code_challenge_methods_supported: vec!["S256".to_owned()],
            registration_endpoint: append_public_endpoint(&issuer, "/register"),
            grant_types_supported: vec![
                "authorization_code".to_owned(),
                "refresh_token".to_owned(),
            ],
            issuer: issuer.clone(),
            response_types_supported: vec!["code".to_owned()],
            revocation_endpoint: append_public_endpoint(&issuer, "/oauth/revoke"),
            revocation_endpoint_auth_methods_supported: vec!["none".to_owned()],
            scopes_supported: vec![MCP_SCOPE.to_owned(), OFFLINE_ACCESS_SCOPE.to_owned()],
            token_endpoint: append_public_endpoint(&issuer, "/oauth/token"),
            // Keep discovery truthful. Advertising private_key_jwt before
            // validating client assertions makes ChatGPT select a flow the
            // server cannot actually complete.
            token_endpoint_auth_methods_supported: vec!["none".to_owned()],
            jwks_uri: append_public_endpoint(&issuer, "/oauth/jwks.json"),
        },
    )
}

pub(super) async fn jwks(
    State(state): State<Arc<McpServerState>>,
    _headers: HeaderMap,
) -> Response {
    json_no_store(StatusCode::OK, state.oauth.signing_key.jwks())
}

#[derive(Debug, Clone, Deserialize)]
pub(super) struct AuthorizeRequest {
    #[serde(default)]
    pub(super) response_type: Option<String>,
    #[serde(default)]
    pub(super) client_id: Option<String>,
    #[serde(default)]
    pub(super) redirect_uri: Option<String>,
    #[serde(default)]
    pub(super) state: Option<String>,
    #[serde(default)]
    pub(super) code_challenge: Option<String>,
    #[serde(default)]
    pub(super) code_challenge_method: Option<String>,
    #[serde(default)]
    pub(super) resource: Option<String>,
    #[serde(default)]
    pub(super) scope: Option<String>,
    #[serde(default)]
    pub(super) password: Option<String>,
    #[serde(default)]
    pub(super) ui_locale: Option<String>,
    #[serde(default)]
    pub(super) decision: Option<String>,
}

#[derive(Debug, Clone)]
pub(super) struct ValidatedAuthorizationRequest {
    pub(super) client_id: String,
    pub(super) client_name: Option<String>,
    pub(super) redirect_uri: String,
    pub(super) state: String,
    pub(super) code_challenge: String,
    pub(super) issuer: String,
    pub(super) resource: String,
    pub(super) scope: String,
}

#[derive(Debug, Clone)]
pub(super) struct ValidatedAuthorizationClient {
    pub(super) client_id: String,
    pub(super) client_name: Option<String>,
    pub(super) redirect_uri: String,
    pub(super) issuer: String,
}

#[derive(Debug, Clone)]
pub(super) enum AuthorizationValidationError {
    /// The client identity or redirect URI is not trustworthy, so returning an
    /// OAuth redirect would create an open redirect or leak request details.
    Local(OAuthRequestError),
    /// The client and redirect URI are already validated. RFC 9207 requires the
    /// authorization-server issuer on both successful and error callbacks when
    /// the metadata advertises issuer identification support.
    Redirect {
        redirect_uri: String,
        state: Option<String>,
        issuer: String,
        error: OAuthRequestError,
    },
}

impl AuthorizationValidationError {
    pub(super) fn into_response(self, headers: &HeaderMap, locale: oauth_ui::Locale) -> Response {
        match self {
            Self::Local(error) => authorization_local_error(
                StatusCode::BAD_REQUEST,
                headers,
                locale,
                error.error,
                error.description,
            ),
            Self::Redirect {
                redirect_uri,
                state,
                issuer,
                error,
            } => authorization_error_redirect(
                redirect_uri.as_str(),
                state.as_deref(),
                issuer.as_str(),
                &error,
            ),
        }
    }
}

pub(super) async fn validate_authorization_client(
    state: &McpServerState,
    headers: &HeaderMap,
    request: &AuthorizeRequest,
) -> Result<ValidatedAuthorizationClient, OAuthRequestError> {
    let client_id = request
        .client_id
        .as_deref()
        .filter(|value| !value.trim().is_empty() && value.len() <= MAX_OAUTH_URI_BYTES)
        .ok_or_else(|| {
            OAuthRequestError::new(
                "invalid_request",
                "client_id is required and must be at most 4096 bytes",
            )
        })?;
    // A client id resolves in two ways: a dynamically registered public client
    // (RFC 7591) or a client metadata document URL (CIMD) hosted by the client.
    // Both reduce to the same validated redirect-URI list.
    let (client_name, client_redirect_uris) = match state
        .oauth
        .registered_clients
        .get(client_id)
        .map(|entry| (entry.client_name.clone(), entry.redirect_uris.clone()))
    {
        Some(registered) => registered,
        None => {
            let cimd_client = load_cimd_client(state, client_id).await.map_err(|error| {
                tracing::warn!(
                    client_id,
                    diagnostic = %error,
                    "client metadata document validation failed"
                );
                OAuthRequestError::new(
                    "invalid_client",
                    "the client is not registered and its metadata document could not be validated",
                )
            })?;
            (cimd_client.client_name, cimd_client.redirect_uris)
        }
    };
    let redirect_uri = request
        .redirect_uri
        .as_deref()
        .filter(|value| !value.trim().is_empty() && value.len() <= MAX_OAUTH_URI_BYTES)
        .ok_or_else(|| {
            OAuthRequestError::new(
                "invalid_request",
                "redirect_uri is required and must be at most 4096 bytes",
            )
        })?;
    let redirect_matches_client = client_redirect_uris.iter().any(|uri| uri == redirect_uri);
    if !redirect_matches_client {
        return Err(OAuthRequestError::new(
            "invalid_request",
            "redirect_uri is not registered for this client",
        ));
    }
    let client_name = client_name.or_else(|| Some("MCP client".to_owned()));
    Ok(ValidatedAuthorizationClient {
        client_id: client_id.to_owned(),
        client_name,
        redirect_uri: redirect_uri.to_owned(),
        issuer: state.issuer_for_headers(headers),
    })
}

pub(super) async fn validate_authorization_request(
    state: &McpServerState,
    headers: &HeaderMap,
    request: &AuthorizeRequest,
) -> Result<ValidatedAuthorizationRequest, AuthorizationValidationError> {
    let client = validate_authorization_client(state, headers, request)
        .await
        .map_err(AuthorizationValidationError::Local)?;
    let redirect_error = |error| AuthorizationValidationError::Redirect {
        redirect_uri: client.redirect_uri.clone(),
        state: request.state.clone(),
        issuer: client.issuer.clone(),
        error,
    };

    if request.response_type.as_deref() != Some("code") {
        return Err(redirect_error(OAuthRequestError::new(
            "unsupported_response_type",
            "response_type=code is required",
        )));
    }
    let state_value = request
        .state
        .as_deref()
        .filter(|value| !value.is_empty() && value.len() <= MAX_OAUTH_URI_BYTES)
        .ok_or_else(|| {
            redirect_error(OAuthRequestError::new(
                "invalid_request",
                "state is required and must be at most 4096 bytes",
            ))
        })?;
    let code_challenge = request
        .code_challenge
        .as_deref()
        .filter(|value| valid_pkce_challenge(value))
        .ok_or_else(|| {
            redirect_error(OAuthRequestError::new(
                "invalid_request",
                "a valid S256 code_challenge is required",
            ))
        })?;
    if request.code_challenge_method.as_deref() != Some("S256") {
        return Err(redirect_error(OAuthRequestError::new(
            "invalid_request",
            "code_challenge_method=S256 is required",
        )));
    }
    // RFC 8707 makes the resource indicator optional. A client that omits it
    // gets a grant bound to this MCP resource, so audience restriction still
    // holds for clients that never send one; an explicit value must match.
    let expected_resource = state.public_resource(headers);
    let resource = match request
        .resource
        .as_deref()
        .filter(|value| !value.is_empty())
    {
        Some(resource) if resource != expected_resource => {
            return Err(redirect_error(OAuthRequestError::new(
                "invalid_target",
                "resource does not match the MCP resource metadata",
            )));
        }
        Some(resource) => resource,
        None => expected_resource.as_str(),
    };
    let scope = normalize_scope(request.scope.as_deref()).map_err(redirect_error)?;
    Ok(ValidatedAuthorizationRequest {
        client_id: client.client_id,
        client_name: client.client_name,
        redirect_uri: client.redirect_uri,
        state: state_value.to_owned(),
        code_challenge: code_challenge.to_owned(),
        issuer: client.issuer,
        resource: resource.to_owned(),
        scope,
    })
}

pub(super) async fn authorize_get(
    State(state): State<Arc<McpServerState>>,
    headers: HeaderMap,
    request: Result<Query<AuthorizeRequest>, axum::extract::rejection::QueryRejection>,
) -> Response {
    let Query(request) = match request {
        Ok(request) => request,
        Err(_) => {
            return authorization_local_error(
                StatusCode::BAD_REQUEST,
                &headers,
                oauth_ui::Locale::for_request(&headers, None),
                "invalid_request",
                "the authorization request must contain valid query parameters",
            );
        }
    };
    let locale = oauth_ui::Locale::for_request(&headers, request.ui_locale.as_deref());
    match validate_authorization_request(&state, &headers, &request).await {
        Ok(request) => authorization_html(
            StatusCode::OK,
            oauth_ui::consent(&request, locale, None),
            OAuthPagePolicy::Consent,
        ),
        Err(error) => error.into_response(&headers, locale),
    }
}

pub(super) async fn authorize_post(
    State(state): State<Arc<McpServerState>>,
    headers: HeaderMap,
    request: Result<Form<AuthorizeRequest>, axum::extract::rejection::FormRejection>,
) -> Response {
    if !state.is_enabled() {
        return mcp_auth_disabled();
    }
    let expected_generation = state.oauth.current_token_generation();
    let expected_resource = state.configured_public_url();
    let expected_issuer = state.configured_oauth_issuer_url();
    let Form(request) = match request {
        Ok(request) => request,
        Err(error) => {
            tracing::warn!(
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "MCP OAuth authorization form is invalid",
                    &error,
                ),
                "rejecting invalid MCP OAuth authorization request"
            );
            return authorization_local_error(
                StatusCode::BAD_REQUEST,
                &headers,
                oauth_ui::Locale::for_request(&headers, None),
                "invalid_request",
                "the authorization request body must be a valid form",
            );
        }
    };
    let locale = oauth_ui::Locale::for_request(&headers, request.ui_locale.as_deref());
    let validated = match validate_authorization_request(&state, &headers, &request).await {
        Ok(request) => request,
        Err(error) => return error.into_response(&headers, locale),
    };
    // A denial still validates the client and callback, but never needs the
    // password and must not mint a code or count as a failed password attempt.
    if request.decision.as_deref() == Some("deny") {
        return authorization_error_redirect(
            &validated.redirect_uri,
            Some(&validated.state),
            &validated.issuer,
            &OAuthRequestError::new("access_denied", "the user cancelled authorization"),
        );
    }
    if request
        .decision
        .as_deref()
        .is_some_and(|decision| decision != "allow")
    {
        return authorization_error_redirect(
            &validated.redirect_uri,
            Some(&validated.state),
            &validated.issuer,
            &OAuthRequestError::new("invalid_request", "unsupported authorization decision"),
        );
    }
    if let Err(error) = state
        .verify_oauth_password(request.password.as_deref().unwrap_or(""), &headers)
        .await
    {
        let (status, message) = match error {
            OAuthPasswordError::NotConfigured => (
                StatusCode::SERVICE_UNAVAILABLE,
                oauth_ui::PasswordError::Unavailable,
            ),
            OAuthPasswordError::Invalid => {
                (StatusCode::UNAUTHORIZED, oauth_ui::PasswordError::Invalid)
            }
            OAuthPasswordError::Locked(_seconds) => (
                StatusCode::TOO_MANY_REQUESTS,
                oauth_ui::PasswordError::Locked,
            ),
        };
        let mut response = authorization_html(
            status,
            oauth_ui::consent(&validated, locale, Some(message)),
            OAuthPagePolicy::Consent,
        );
        if let OAuthPasswordError::Locked(seconds) = error
            && let Ok(value) = HeaderValue::try_from(seconds.to_string())
        {
            response.headers_mut().insert(header::RETRY_AFTER, value);
        }
        return response;
    }

    // Re-check control state under `update_lock` only while minting the code so
    // external CIMD fetches and Argon2 checks never stall control/token paths.
    let _control_guard = state.control.update_lock.lock().await;
    if !state.is_enabled() {
        return mcp_auth_disabled();
    }
    if state.oauth.current_token_generation() != expected_generation
        || state.configured_public_url() != expected_resource
        || state.configured_oauth_issuer_url() != expected_issuer
    {
        return authorization_error_redirect(
            validated.redirect_uri.as_str(),
            Some(validated.state.as_str()),
            validated.issuer.as_str(),
            &OAuthRequestError::new(
                "temporarily_unavailable",
                "authorization server configuration changed; retry authorization",
            ),
        );
    }
    let _authorization_guard = state.oauth.authorization_lock.lock().await;
    state.oauth.purge_expired();
    if state.oauth.authorization_codes.len() >= MAX_OUTSTANDING_AUTHORIZATION_CODES {
        return authorization_error_redirect(
            validated.redirect_uri.as_str(),
            Some(validated.state.as_str()),
            validated.issuer.as_str(),
            &OAuthRequestError::new(
                "temporarily_unavailable",
                "too many outstanding authorization requests; retry shortly",
            ),
        );
    }
    let code = crate::server::issue_token();
    let callback_issuer = validated.issuer.clone();
    state.oauth.authorization_codes.insert(
        code.clone(),
        AuthorizationCodeRecord {
            client_id: validated.client_id,
            redirect_uri: validated.redirect_uri.clone(),
            issuer: validated.issuer,
            resource: validated.resource,
            scope: validated.scope,
            code_challenge: validated.code_challenge,
            expires_at: Instant::now() + AUTHORIZATION_CODE_TTL,
        },
    );

    let mut redirect = match Url::parse(validated.redirect_uri.as_str()) {
        Ok(redirect) => redirect,
        Err(error) => {
            tracing::error!(
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "failed to rebuild a previously validated MCP OAuth redirect URI",
                    &error,
                ),
                "MCP OAuth redirect URI invariant failed"
            );
            return authorization_local_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                &headers,
                locale,
                "server_error",
                "the registered redirect URI could not be rebuilt",
            );
        }
    };
    redirect
        .query_pairs_mut()
        .append_pair("code", code.as_str())
        .append_pair("state", validated.state.as_str())
        .append_pair("iss", callback_issuer.as_str());
    // The authorization form is submitted with POST. A 303 explicitly tells
    // ChatGPT (and a browser) to follow the callback with GET instead of
    // replaying the password-bearing POST as a 307 would do.
    let mut response = Redirect::to(redirect.as_str()).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    response
}

pub(super) fn authorization_error_redirect(
    redirect_uri: &str,
    state: Option<&str>,
    issuer: &str,
    error: &OAuthRequestError,
) -> Response {
    let mut redirect = match Url::parse(redirect_uri) {
        Ok(redirect) => redirect,
        Err(parse_error) => {
            tracing::error!(
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "failed to rebuild an MCP OAuth error redirect URI",
                    &parse_error,
                ),
                "returning MCP OAuth error without redirect"
            );
            return error.clone().into_response();
        }
    };
    {
        let mut query = redirect.query_pairs_mut();
        query
            .append_pair("error", error.error)
            .append_pair("error_description", error.description)
            .append_pair("iss", issuer);
        if let Some(state) = state.filter(|value| !value.is_empty()) {
            query.append_pair("state", state);
        }
    }
    let mut response = Redirect::to(redirect.as_str()).into_response();
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    response
        .headers_mut()
        .insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    response
}

pub(super) enum OAuthPagePolicy {
    Consent,
    Error,
}

pub(super) fn authorization_html(
    status: StatusCode,
    html: String,
    page: OAuthPagePolicy,
) -> Response {
    let mut response = Html(html).into_response();
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    headers.insert(
        axum::http::HeaderName::from_static("content-security-policy"),
        authorization_content_security_policy(page),
    );
    headers.insert(
        axum::http::HeaderName::from_static("x-frame-options"),
        HeaderValue::from_static("DENY"),
    );
    headers.insert(
        axum::http::HeaderName::from_static("referrer-policy"),
        HeaderValue::from_static("no-referrer"),
    );
    headers.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    response
}

pub(super) fn authorization_content_security_policy(page: OAuthPagePolicy) -> HeaderValue {
    // Chromium and WebKit enforce `form-action` across the redirect chain
    // after a form POST. Omitting it on consent pages allows callback relays
    // because `default-src` has no fallback for form actions. The redirect
    // from Agena is still bound to the exact validated `redirect_uri`.
    let (form_action, fallback) = match page {
        OAuthPagePolicy::Consent => (
            "",
            "default-src 'none'; style-src 'unsafe-inline'; img-src data:; base-uri 'none'; frame-ancestors 'none'",
        ),
        OAuthPagePolicy::Error => (
            " form-action 'none';",
            "default-src 'none'; style-src 'unsafe-inline'; img-src data:; form-action 'none'; base-uri 'none'; frame-ancestors 'none'",
        ),
    };
    let script_hash = oauth_ui::script_hash();
    let policy = format!(
        "default-src 'none'; script-src 'sha256-{script_hash}'; style-src 'unsafe-inline'; img-src data:;{form_action} base-uri 'none'; frame-ancestors 'none'"
    );
    HeaderValue::try_from(policy).unwrap_or_else(|_| HeaderValue::from_static(fallback))
}

pub(super) fn authorization_local_error(
    status: StatusCode,
    headers: &HeaderMap,
    locale: oauth_ui::Locale,
    code: &'static str,
    description: &'static str,
) -> Response {
    if oauth_ui::wants_html(headers) {
        authorization_html(
            status,
            oauth_ui::error(locale, code, description),
            OAuthPagePolicy::Error,
        )
    } else {
        oauth_error(status, code, description)
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct TokenRequest {
    pub(super) grant_type: String,
    #[serde(default)]
    pub(super) code: Option<String>,
    #[serde(default)]
    pub(super) redirect_uri: Option<String>,
    #[serde(default)]
    pub(super) client_id: Option<String>,
    #[serde(default)]
    pub(super) code_verifier: Option<String>,
    #[serde(default)]
    pub(super) refresh_token: Option<String>,
    #[serde(default)]
    pub(super) resource: Option<String>,
    #[serde(default)]
    pub(super) scope: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(super) struct TokenResponse {
    pub(super) access_token: String,
    pub(super) token_type: &'static str,
    pub(super) expires_in: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) refresh_token: Option<String>,
    pub(super) scope: String,
}

pub(super) fn token_client_id(
    headers: &HeaderMap,
    form_client_id: Option<String>,
) -> Result<Option<String>, OAuthTokenError> {
    let form_client_id = form_client_id.filter(|id| !id.is_empty());
    let authorization = headers.get_all(header::AUTHORIZATION);
    let mut values = authorization.iter();
    let Some(value) = values.next() else {
        return Ok(form_client_id);
    };
    let invalid_client = || {
        OAuthTokenError::new(
            "invalid_client",
            "Basic credentials must contain a valid client_id and an empty password",
        )
    };
    if values.next().is_some() {
        return Err(invalid_client());
    }
    let mut parts = value
        .to_str()
        .map_err(|_| invalid_client())?
        .split_ascii_whitespace();
    if !parts
        .next()
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("basic"))
    {
        return Ok(form_client_id);
    }
    let credentials = parts
        .next()
        .filter(|_| parts.next().is_none())
        .and_then(|encoded| STANDARD.decode(encoded).ok())
        .ok_or_else(invalid_client)?;
    let credentials = std::str::from_utf8(&credentials).map_err(|_| invalid_client())?;
    let (encoded_id, _) = credentials
        .split_once(':')
        .filter(|(_, password)| password.is_empty())
        .ok_or_else(invalid_client)?;
    // RFC 6749 section 2.3.1 form-encodes each credential before Base64.
    if encoded_id.split('%').skip(1).any(|suffix| {
        !suffix
            .as_bytes()
            .get(..2)
            .is_some_and(|digits| digits.iter().all(u8::is_ascii_hexdigit))
    }) {
        return Err(invalid_client());
    }
    let decoded_id = urlencoding::decode(&encoded_id.replace('+', " "))
        .map_err(|_| invalid_client())?
        .into_owned();
    if decoded_id.is_empty()
        || decoded_id.len() > MAX_OAUTH_URI_BYTES
        || form_client_id.as_ref().is_some_and(|id| id != &decoded_id)
    {
        return Err(invalid_client());
    }
    Ok(Some(decoded_id))
}

pub(super) async fn token(
    State(state): State<Arc<McpServerState>>,
    headers: HeaderMap,
    request: Result<Form<TokenRequest>, axum::extract::rejection::FormRejection>,
) -> Response {
    let _control_guard = state.control.update_lock.lock().await;
    if !state.is_enabled() {
        return mcp_auth_disabled();
    }
    let Ok(Form(mut request)) = request else {
        tracing::warn!(target: "agena::server::mcp", "rejecting invalid MCP OAuth token form");
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "the token request body must be a valid form",
        );
    };
    let grant_type = match request.grant_type.as_str() {
        "authorization_code" => "authorization_code",
        "refresh_token" => "refresh_token",
        _ => "<unsupported>",
    };
    let result = async {
        // Check the effective identity again before minting a token.
        if !is_acceptable_oauth_origin(state.public_resource(&headers).as_str()) {
            return Err(OAuthTokenError::new(
                "invalid_target",
                "the MCP resource URL must be HTTPS (loopback HTTP is allowed for local use)",
            ));
        }
        if request.grant_type.len() > 64 {
            return Err(OAuthTokenError::new(
                "invalid_request",
                "grant_type is too long",
            ));
        }
        request.client_id = token_client_id(&headers, request.client_id.take())?;
        let issuer = state.issuer_for_headers(&headers);
        match grant_type {
            "authorization_code" => {
                exchange_authorization_code(&state.oauth, issuer.as_str(), &request).await
            }
            "refresh_token" => refresh_access_token(&state.oauth, issuer.as_str(), &request).await,
            _ => Err(OAuthTokenError::new(
                "unsupported_grant_type",
                "grant_type must be authorization_code or refresh_token",
            )),
        }
    }
    .await;
    match result {
        Ok(response) => {
            tracing::info!(target: "agena::server::mcp", grant_type, "issued MCP OAuth tokens");
            json_no_store(StatusCode::OK, response)
        }
        Err(error) => {
            tracing::warn!(
                target: "agena::server::mcp",
                grant_type,
                oauth_error = error.error,
                description = error.description,
                "rejected MCP OAuth token request"
            );
            error.into_response()
        }
    }
}

pub(super) async fn exchange_authorization_code(
    oauth: &OAuthState,
    issuer: &str,
    request: &TokenRequest,
) -> Result<TokenResponse, OAuthTokenError> {
    let client_id = request
        .client_id
        .as_deref()
        .filter(|value| !value.is_empty() && value.len() <= MAX_OAUTH_URI_BYTES)
        .ok_or_else(|| {
            OAuthTokenError::new(
                "invalid_request",
                "client_id is required and must be at most 4096 bytes",
            )
        })?;
    let code = request
        .code
        .as_deref()
        .filter(|value| !value.is_empty() && value.len() <= MAX_OAUTH_TOKEN_BYTES)
        .ok_or_else(|| {
            OAuthTokenError::new(
                "invalid_request",
                "code is required and must be at most 8192 bytes",
            )
        })?;
    let (_, record) = oauth.authorization_codes.remove(code).ok_or_else(|| {
        OAuthTokenError::new("invalid_grant", "authorization code is invalid or expired")
    })?;
    if record.expires_at <= Instant::now()
        || record.client_id != client_id
        || request
            .redirect_uri
            .as_deref()
            .filter(|value| value.len() <= MAX_OAUTH_URI_BYTES)
            != Some(record.redirect_uri.as_str())
        || !resource_matches_grant(request.resource.as_deref(), &record.resource)
    {
        return Err(OAuthTokenError::new(
            "invalid_grant",
            "authorization code binding is invalid",
        ));
    }
    let verifier = request
        .code_verifier
        .as_deref()
        .filter(|value| (43..=128).contains(&value.len()))
        .ok_or_else(|| OAuthTokenError::new("invalid_grant", "code_verifier is required"))?;
    if !pkce_matches(verifier, record.code_challenge.as_str()) {
        return Err(OAuthTokenError::new(
            "invalid_grant",
            "PKCE verification failed",
        ));
    }
    let access_scope = effective_token_scope(request.scope.as_deref(), &record.scope)?;
    if record.issuer != issuer {
        return Err(OAuthTokenError::new(
            "invalid_grant",
            "authorization code issuer binding is invalid",
        ));
    }
    let response = oauth
        .issue_tokens(
            client_id,
            record.issuer.as_str(),
            record.resource.as_str(),
            access_scope.as_str(),
            None,
        )
        .map_err(|error| {
            tracing::error!(
                diagnostic = %error,
                "MCP OAuth access-token issuance failed"
            );
            OAuthTokenError::new(
                "server_error",
                "the authorization server could not issue an access token",
            )
        })?;
    if let Some(refresh_token) = response.refresh_token.as_deref()
        && let Err(error) = oauth.persist().await
    {
        oauth
            .refresh_tokens
            .remove(&refresh_token_fingerprint(refresh_token));
        tracing::error!(
            diagnostic = %error,
            "MCP OAuth issued token could not be persisted"
        );
        return Err(OAuthTokenError::new(
            "server_error",
            "the authorization server could not persist the issued token",
        ));
    }
    Ok(response)
}

pub(super) async fn refresh_access_token(
    oauth: &OAuthState,
    issuer: &str,
    request: &TokenRequest,
) -> Result<TokenResponse, OAuthTokenError> {
    let client_id = request
        .client_id
        .as_deref()
        .filter(|value| !value.is_empty() && value.len() <= MAX_OAUTH_URI_BYTES)
        .ok_or_else(|| {
            OAuthTokenError::new(
                "invalid_request",
                "client_id is required and must be at most 4096 bytes",
            )
        })?;
    let refresh_token = request
        .refresh_token
        .as_deref()
        .filter(|value| !value.is_empty() && value.len() <= MAX_OAUTH_TOKEN_BYTES)
        .ok_or_else(|| {
            OAuthTokenError::new(
                "invalid_request",
                "refresh_token is required and must be at most 8192 bytes",
            )
        })?;
    let refresh_key = refresh_token_fingerprint(refresh_token);
    // Serialize rotation so two concurrent uses of the same refresh token can
    // never both observe `used == false` and mint independent token families.
    let _rotation_guard = oauth.refresh_rotation_lock.lock().await;
    let mut current = oauth
        .refresh_tokens
        .get_mut(refresh_key.as_str())
        .ok_or_else(|| {
            OAuthTokenError::new("invalid_grant", "refresh token is invalid or expired")
        })?;
    if current.expires_at <= unix_timestamp()
        || current.client_id != client_id
        || current.issuer != issuer
        || !resource_matches_grant(request.resource.as_deref(), &current.resource)
        || !scope_contains(current.scope.as_str(), OFFLINE_ACCESS_SCOPE)
        || current.revoked
    {
        return Err(OAuthTokenError::new(
            "invalid_grant",
            "refresh token binding is invalid",
        ));
    }
    let access_scope = effective_token_scope(request.scope.as_deref(), &current.scope)?;
    if current.used {
        let family_id = current.family_id.clone();
        let expected_resource = current.resource.clone();
        drop(current);
        let now = Instant::now();
        if let Some(cached) = oauth.recent_rotations.get(refresh_key.as_str()) {
            let matches = cached.expires_at > now
                && cached.family_id == family_id
                && cached.client_id == client_id
                && cached.issuer == issuer
                && cached.resource == expected_resource
                && cached.scope == access_scope;
            if matches {
                tracing::info!(
                    target: "agena::server::mcp",
                    family_id = %family_id,
                    "serving idempotent MCP OAuth refresh-token retry within rotation grace window"
                );
                return Ok(cached.response.clone());
            }
        }
        oauth.evict_recent_rotations_for_family(&family_id);
        for mut entry in oauth.refresh_tokens.iter_mut() {
            if entry.family_id == family_id {
                entry.revoked = true;
            }
        }
        if let Err(error) = oauth.persist().await {
            tracing::error!(
                error = %error,
                family_id = %family_id,
                "failed to persist revoked MCP OAuth refresh-token family after replay detection"
            );
            return Err(OAuthTokenError::new(
                "server_error",
                "the authorization server could not persist the revoked token family",
            ));
        }
        return Err(OAuthTokenError::new(
            "invalid_grant",
            "refresh token replay detected; the token family has been revoked",
        ));
    }
    current.used = true;
    let record = current.clone();
    drop(current);
    let response = match oauth.issue_tokens(
        client_id,
        record.issuer.as_str(),
        record.resource.as_str(),
        access_scope.as_str(),
        Some(&record),
    ) {
        Ok(response) => response,
        Err(error) => {
            if let Some(mut previous) = oauth.refresh_tokens.get_mut(refresh_key.as_str()) {
                previous.used = false;
            }
            tracing::error!(
                diagnostic = %error,
                "MCP OAuth refresh-token rotation failed during token issuance"
            );
            return Err(OAuthTokenError::new(
                "server_error",
                "the authorization server could not issue an access token",
            ));
        }
    };
    if let Err(error) = oauth.persist().await {
        if let Some(rotated) = response.refresh_token.as_deref() {
            oauth
                .refresh_tokens
                .remove(&refresh_token_fingerprint(rotated));
        }
        if let Some(mut previous) = oauth.refresh_tokens.get_mut(refresh_key.as_str()) {
            previous.used = false;
        }
        tracing::error!(
            diagnostic = %error,
            "MCP OAuth rotated refresh token could not be persisted"
        );
        return Err(OAuthTokenError::new(
            "server_error",
            "the authorization server could not persist the rotated token",
        ));
    }
    // Once a family advances to a new generation, any prior generation's grace
    // cache is invalidated immediately so replaying an older token is still
    // caught as a replay attack.
    oauth.evict_recent_rotations_for_family(&record.family_id);
    if !oauth.refresh_reuse_grace.is_zero() {
        oauth.recent_rotations.insert(
            refresh_key,
            RecentRefreshRotation {
                family_id: record.family_id,
                client_id: client_id.to_owned(),
                issuer: record.issuer,
                resource: record.resource,
                scope: access_scope,
                response: response.clone(),
                expires_at: Instant::now() + oauth.refresh_reuse_grace,
            },
        );
    }
    Ok(response)
}

#[derive(Debug, Deserialize)]
pub(super) struct RevokeRequest {
    pub(super) token: String,
    #[serde(default)]
    pub(super) client_id: Option<String>,
}

pub(super) async fn revoke(
    State(state): State<Arc<McpServerState>>,
    request: Result<Form<RevokeRequest>, axum::extract::rejection::FormRejection>,
) -> Response {
    let _control_guard = state.control.update_lock.lock().await;
    let Form(request) = match request {
        Ok(request) => request,
        Err(error) => {
            tracing::warn!(
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "MCP OAuth revocation form is invalid",
                    &error,
                ),
                "rejecting invalid MCP OAuth revocation request"
            );
            return oauth_error(
                StatusCode::BAD_REQUEST,
                "invalid_request",
                "the revocation request body must be a valid form",
            );
        }
    };
    if request.token.trim().is_empty() || request.token.len() > MAX_OAUTH_TOKEN_BYTES {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "token is required and must be at most 8192 bytes",
        );
    }
    if let Some(client_id) = request.client_id.as_deref()
        && client_id.len() > MAX_OAUTH_URI_BYTES
    {
        return oauth_error(
            StatusCode::BAD_REQUEST,
            "invalid_request",
            "client_id must be at most 4096 bytes",
        );
    }
    let mut changed = false;
    if let Some(claims) = state
        .oauth
        .verified_access_token_claims(request.token.as_str())
        && request
            .client_id
            .as_deref()
            .is_none_or(|client_id| client_id == claims.sub)
    {
        changed |= state
            .oauth
            .revoked_jti
            .insert(claims.jti, claims.exp)
            .is_none();
    }
    changed |= state
        .oauth
        .revoke_refresh_token_family(&request.token, request.client_id.as_deref())
        .await;
    if changed && let Err(error) = state.oauth.persist().await {
        tracing::error!(error = %error, "failed to persist revoked MCP OAuth token");
        return oauth_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "server_error",
            "the token revocation could not be persisted",
        );
    }
    json_no_store(StatusCode::OK, serde_json::json!({}))
}

pub(super) async fn require_mcp_enabled(
    State(state): State<Arc<McpServerState>>,
    request: axum::http::Request<Body>,
    next: middleware::Next,
) -> Response {
    if state.is_enabled() {
        return next.run(request).await;
    }

    // Keep the Agena Web/TUI control plane alive while removing the complete
    // public MCP surface. A disabled connector should not be able to discover
    // OAuth metadata, register a client, or continue using a bearer token.
    mcp_auth_disabled()
}

/// Authorization requirement of one `/mcp` request that carried no valid token.
#[derive(Debug, Clone)]
pub(super) enum McpAuthRequirement {
    NotRequired,
    ToolCall(serde_json::Value),
    Transport,
}

/// Decide whether one unauthenticated `/mcp` request may proceed.
///
/// Protocol discovery (initialize, ping, list operations, notifications) always
/// proceeds: an MCP client has to discover tools before it can obtain a token.
/// Tool invocations are checked one by one against the tool catalog, so a batch
/// cannot smuggle a protected call past an anonymous one, and a single protected
/// call is answered with an in-band authentication challenge so the client can
/// start the OAuth flow without losing the JSON-RPC exchange.
pub(super) async fn tool_call_auth_requirement(
    state: &McpServerState,
    metadata: Arc<McpRequestMetadata>,
) -> Result<McpAuthRequirement, String> {
    if metadata.tool_calls.is_empty() {
        return Ok(McpAuthRequirement::NotRequired);
    }
    let requirements = state.exposed_tool_auth_requirements().await;
    MCP_METADATA
        .run(move || {
            let protected = metadata.tool_calls.iter().find(|(target, _)| {
                target
                    .as_ref()
                    .and_then(|name| requirements.get(name).copied())
                    .unwrap_or(true)
            });
            match protected {
                Some(_) if metadata.is_batch => McpAuthRequirement::Transport,
                Some((_, Some(id))) => McpAuthRequirement::ToolCall(id.clone()),
                Some((_, None)) => McpAuthRequirement::Transport,
                None => McpAuthRequirement::NotRequired,
            }
        })
        .await
        .map_err(|error| format!("MCP authentication metadata worker failed: {error}"))
}

pub(super) async fn require_mcp_bearer(
    State(state): State<Arc<McpServerState>>,
    headers: HeaderMap,
    request: axum::http::Request<Body>,
    next: middleware::Next,
) -> Response {
    let resource = state.public_resource(&headers);
    let issuer = state.issuer_for_headers(&headers);
    let authorized = bearer_token(&headers).is_some_and(|token| {
        state
            .oauth
            .validate_access_token(token.as_str(), issuer.as_str(), resource.as_str())
    });
    if authorized {
        return next.run(request).await;
    }

    if request.method() != axum::http::Method::POST {
        return mcp_unauthorized(&issuer, &resource);
    }

    let (mut parts, body) = request.into_parts();
    let body = match to_bytes(body, MAX_MCP_METADATA_BODY_BYTES).await {
        Ok(body) => body,
        Err(error) => return mcp_request_body_error(&error),
    };
    let metadata = match request_metadata(&mut parts, body.clone()).await {
        Ok(metadata) => metadata,
        Err(error) => return mcp_worker_unavailable(error),
    };
    let requirement = match tool_call_auth_requirement(&state, metadata).await {
        Ok(requirement) => requirement,
        Err(error) => return mcp_worker_unavailable(error),
    };
    match requirement {
        McpAuthRequirement::NotRequired => {
            next.run(axum::http::Request::from_parts(parts, Body::from(body)))
                .await
        }
        McpAuthRequirement::ToolCall(id) => {
            match MCP_REWRITES
                .run(move || mcp_tool_authentication_required(&issuer, &resource, id))
                .await
            {
                Ok(response) => response,
                Err(error) => mcp_worker_unavailable(format!(
                    "MCP authentication response worker failed: {error}"
                )),
            }
        }
        McpAuthRequirement::Transport => mcp_unauthorized(&issuer, &resource),
    }
}

pub(super) fn mcp_unauthorized(issuer: &str, resource: &str) -> Response {
    let value = mcp_www_authenticate(issuer, resource, None, None);
    let mut response = (
        StatusCode::UNAUTHORIZED,
        Json(serde_json::json!({
            "error": "invalid_token",
            "error_description": "A valid Agena MCP OAuth access token is required."
        })),
    )
        .into_response();
    match HeaderValue::try_from(value) {
        Ok(value) => {
            response
                .headers_mut()
                .insert(header::WWW_AUTHENTICATE, value);
        }
        Err(error) => {
            tracing::error!(
                target: "agena::server::mcp",
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "construct MCP WWW-Authenticate response header",
                    &error,
                ),
                "MCP unauthorized response omitted an invalid challenge header"
            );
        }
    }
    response
}

pub(super) fn mcp_tool_authentication_required(
    issuer: &str,
    resource: &str,
    id: serde_json::Value,
) -> Response {
    json_no_store(
        StatusCode::OK,
        mcp_tool_authentication_payload(issuer, resource, id),
    )
}

pub(super) fn mcp_tool_authentication_payload(
    issuer: &str,
    resource: &str,
    id: serde_json::Value,
) -> serde_json::Value {
    let challenge = mcp_www_authenticate(
        issuer,
        resource,
        Some("invalid_token"),
        Some("A valid Agena MCP OAuth access token is required."),
    );
    serde_json::json!({
        "jsonrpc": "2.0",
        "id": id,
        "result": {
            "content": [{
                "type": "text",
                "text": "Authentication required: a valid Agena MCP OAuth access token is required."
            }],
            "isError": true,
            "_meta": {
                "mcp/www_authenticate": [challenge]
            }
        }
    })
}

pub(super) fn mcp_www_authenticate(
    _issuer: &str,
    resource: &str,
    error: Option<&str>,
    description: Option<&str>,
) -> String {
    let metadata_url = protected_resource_metadata_url(resource);
    let mut value = format!(
        "Bearer resource_metadata=\"{}\", scope=\"{}\"",
        metadata_url, MCP_SCOPE
    );
    if let Some(error) = error {
        value.push_str(", error=\"");
        value.push_str(&escape_auth_param(error));
        value.push('"');
    }
    if let Some(description) = description {
        value.push_str(", error_description=\"");
        value.push_str(&escape_auth_param(description));
        value.push('"');
    }
    value
}

pub(super) fn escape_auth_param(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

#[derive(Debug, Clone)]
pub(super) struct OAuthRequestError {
    pub(super) error: &'static str,
    pub(super) description: &'static str,
}

impl OAuthRequestError {
    pub(super) const fn new(error: &'static str, description: &'static str) -> Self {
        Self { error, description }
    }
}

impl IntoResponse for OAuthRequestError {
    fn into_response(self) -> Response {
        oauth_error(StatusCode::BAD_REQUEST, self.error, self.description)
    }
}

#[derive(Debug, Clone)]
pub(super) struct OAuthTokenError {
    pub(super) error: &'static str,
    pub(super) description: &'static str,
}

impl OAuthTokenError {
    pub(super) const fn new(error: &'static str, description: &'static str) -> Self {
        Self { error, description }
    }
}

impl IntoResponse for OAuthTokenError {
    fn into_response(self) -> Response {
        let status = match self.error {
            "invalid_client" => StatusCode::UNAUTHORIZED,
            "server_error" => StatusCode::INTERNAL_SERVER_ERROR,
            "temporarily_unavailable" => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::BAD_REQUEST,
        };
        let mut response = oauth_error(status, self.error, self.description);
        if status == StatusCode::UNAUTHORIZED {
            response.headers_mut().insert(
                header::WWW_AUTHENTICATE,
                HeaderValue::from_static("Basic realm=\"Agena MCP OAuth\""),
            );
        }
        response
    }
}

#[derive(Debug, Serialize)]
pub(super) struct OAuthErrorBody {
    pub(super) error: &'static str,
    pub(super) error_description: &'static str,
}

pub(super) fn oauth_error(
    status: StatusCode,
    error: &'static str,
    description: &'static str,
) -> Response {
    json_no_store(
        status,
        OAuthErrorBody {
            error,
            error_description: description,
        },
    )
}

pub(super) fn json_no_store<T: Serialize>(status: StatusCode, value: T) -> Response {
    let mut response = (status, Json(value)).into_response();
    let headers = response.headers_mut();
    headers.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    headers.insert(header::PRAGMA, HeaderValue::from_static("no-cache"));
    headers.insert(
        axum::http::HeaderName::from_static("x-content-type-options"),
        HeaderValue::from_static("nosniff"),
    );
    response
}
