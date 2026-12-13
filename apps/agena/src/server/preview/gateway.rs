//! Root-path reverse proxy on capability-bound, isolated preview hostnames.
use futures_util::StreamExt;
use std::{
    future::Future,
    sync::{Arc, OnceLock},
    time::Duration,
};

use axum::{
    Json,
    body::Body,
    extract::{FromRequestParts, Path, State, ws::WebSocketUpgrade},
    http::{HeaderMap, HeaderName, HeaderValue, Method, Request, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use url::Url;

use super::{
    access::{PreviewAccessRequest, PreviewAccessResponse, PreviewGrant, run_generation},
    registry::{build_proxy_target_url, websocket_target_url},
    static_lease::{PreviewLeaseTarget, PreviewPathLease},
    static_serve::{
        apply_opaque_document_headers, apply_subresource_headers, inject_proxy_runtime_shim,
    },
};
use crate::{ApiResult, AppError, AppState};

pub(crate) async fn create_access(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    Json(input): Json<PreviewAccessRequest>,
) -> ApiResult<Json<PreviewAccessResponse>> {
    let record = state
        .workspace_preview_registry
        .get_by_id(&id)
        .await
        .ok_or_else(|| AppError::not_found("preview session not found"))?;
    // An authenticated user may deliberately attach an external dev server.
    // Agent browser access separately requires a child owned by this runtime.
    if !state.workspace_preview_runtime.can_proxy_record(&record) {
        return Err(AppError::conflict(
            "preview process is not owned by this server; restart the preview",
        ));
    }
    let backend_origin = backend_origin_for_access(&input.backend_origin, &headers)?;
    let grant = state
        .workspace_preview_access
        .issue(&record, &backend_origin, &input.workbench_origin)
        .await?;
    Ok(Json(grant))
}

fn backend_origin_for_access(hint: &str, headers: &HeaderMap) -> ApiResult<String> {
    let hint = super::access::parse_origin(hint)?;
    let Some(authority) = headers
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
    else {
        return Ok(hint.origin().ascii_serialization());
    };
    // Vite changes Host to its backend target; SSH forwarding preserves the
    // client-facing authority. Both are more accurate than the SPA's origin.
    let mut actual = super::access::parse_origin(&format!("http://{authority}"))?;
    let forwarded = headers
        .get("x-forwarded-proto")
        .and_then(|value| value.to_str().ok())
        .filter(|value| matches!(*value, "http" | "https"));
    let same_authority = actual.host_str() == hint.host_str() && actual.port() == hint.port();
    let scheme = forwarded.unwrap_or(if same_authority {
        hint.scheme()
    } else {
        "http"
    });
    actual
        .set_scheme(scheme)
        .map_err(|_| AppError::bad_request("invalid backend scheme"))?;
    Ok(actual.origin().ascii_serialization())
}

fn request_host(request: &Request<Body>) -> Option<String> {
    let authority = request
        .headers()
        .get(header::HOST)
        .and_then(|value| value.to_str().ok())
        .or_else(|| {
            request
                .uri()
                .authority()
                .map(|authority| authority.as_str())
        })?;
    let url = Url::parse(&format!("http://{authority}")).ok()?;
    if !url.username().is_empty() || url.password().is_some() {
        return None;
    }
    url.host_str()
        .map(|host| host.trim_end_matches('.').to_ascii_lowercase())
}

fn extract_preview_path_token(path: &str) -> Option<&str> {
    let rest = path.strip_prefix("/_preview/")?;
    let token = match rest.split_once('/') {
        Some((token, _)) => token,
        None => rest,
    };
    (!token.is_empty()).then_some(token)
}

/// Run outside the main auth layer: only a valid preview host or capability
/// path token can reach a preview; expired/unknown tokens and preview hosts
/// can never fall through to the control router or SPA fallback.
pub(crate) async fn dispatch(
    State(state): State<Arc<AppState>>,
    request: Request<Body>,
    next: Next,
) -> Response {
    if let Some(host) = request_host(&request)
        && state.workspace_preview_access.is_preview_host(&host)
    {
        return match proxy(state, &host, request).await {
            Ok(response) => response,
            Err(error) => error.into_response(),
        };
    }
    let path = request.uri().path();
    if path == "/_preview" || path.starts_with("/_preview/") {
        return match dispatch_path_preview(state, request).await {
            Ok(response) => response,
            Err(error) => error.into_response(),
        };
    }
    // This also protects password-disabled local workbenches from scripts in a
    // preview. Main APIs remain header-authenticated; no cookie auth is added.
    // The MCP authorization route separately validates the one opaque-origin
    // form submission its browser consent flow needs.
    if let Some(origin) = request
        .headers()
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        && (state.workspace_preview_access.is_preview_origin(origin)
            || (origin.eq_ignore_ascii_case("null")
                && !crate::server::mcp::accepts_opaque_oauth_form_origin(&request)))
    {
        return AppError::forbidden("preview documents cannot access the Agena control origin")
            .into_response();
    }
    next.run(request).await
}

async fn dispatch_path_preview(
    state: Arc<AppState>,
    request: Request<Body>,
) -> ApiResult<Response> {
    let token = extract_preview_path_token(request.uri().path()).ok_or_else(|| {
        AppError::forbidden("preview access expired or was revoked; reopen the preview")
    })?;
    let lease = state
        .workspace_preview_leases
        .lookup(token)
        .await
        .ok_or_else(|| {
            AppError::forbidden("preview access expired or was revoked; reopen the preview")
        })?;
    match &lease.target {
        PreviewLeaseTarget::StaticDir { canonical_root, .. } => {
            super::static_serve::serve_static_preview(&lease, canonical_root, request).await
        }
        PreviewLeaseTarget::ProxyUpstream {
            preview_id,
            generation,
            ..
        } => {
            let preview_id = preview_id.clone();
            let generation = generation.clone();
            proxy_path_upstream(state, lease, preview_id, generation, request).await
        }
        PreviewLeaseTarget::DirectUpstream { target, .. } => {
            let target = target.clone();
            proxy_direct_upstream(state, lease, target, request).await
        }
    }
}

fn bare_prefix_redirect(request: &Request<Body>, token: &str) -> Option<Response> {
    let bare_prefix = format!("/_preview/{token}");
    if request.uri().path() != bare_prefix
        || !matches!(*request.method(), Method::GET | Method::HEAD)
    {
        return None;
    }
    let mut location = format!("{bare_prefix}/");
    if let Some(query) = request.uri().query() {
        location.push('?');
        location.push_str(query);
    }
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::FOUND;
    if let Ok(value) = HeaderValue::from_str(&location) {
        response.headers_mut().insert(header::LOCATION, value);
    }
    response.headers_mut().insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    response.headers_mut().insert(
        header::ACCESS_CONTROL_EXPOSE_HEADERS,
        HeaderValue::from_static("*"),
    );
    response.headers_mut().insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("cross-origin"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    response.headers_mut().insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    Some(response)
}

async fn proxy_direct_upstream(
    state: Arc<AppState>,
    lease: PreviewPathLease,
    target: Url,
    request: Request<Body>,
) -> ApiResult<Response> {
    if super::routes::is_websocket_upgrade_request(request.headers(), request.method()) {
        return guard_http_response(
            proxy_path_websocket(
                state.clone(),
                request,
                target,
                lease.clone(),
                wait_for_direct_lease_revocation(state.clone(), lease.token.clone()),
            ),
            wait_for_direct_lease_revocation(state, lease.token),
        )
        .await;
    }

    if let Some(redirect) = bare_prefix_redirect(&request, &lease.token) {
        return Ok(redirect);
    }

    guard_http_response(
        proxy_path_http(request, &target, &lease),
        wait_for_direct_lease_revocation(state, lease.token.clone()),
    )
    .await
}

async fn wait_for_direct_lease_revocation(state: Arc<AppState>, token: String) {
    loop {
        if state
            .workspace_preview_leases
            .lookup(&token)
            .await
            .is_none()
        {
            return;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn proxy_path_upstream(
    state: Arc<AppState>,
    lease: PreviewPathLease,
    preview_id: String,
    generation: String,
    request: Request<Body>,
) -> ApiResult<Response> {
    let record = state
        .workspace_preview_registry
        .get_by_id(&preview_id)
        .await
        .ok_or_else(|| AppError::not_found("preview session no longer exists"))?;
    if run_generation(&record) != generation
        || !state.workspace_preview_runtime.can_proxy_record(&record)
    {
        state
            .workspace_preview_leases
            .revoke_by_token(&lease.token)
            .await;
        return Err(AppError::conflict(
            "preview run changed; reopen the preview",
        ));
    }
    let target = state.workspace_preview_access.validate_record(&record)?;

    if super::routes::is_websocket_upgrade_request(request.headers(), request.method()) {
        return guard_http_response(
            proxy_path_websocket(
                state.clone(),
                request,
                target,
                lease.clone(),
                wait_for_path_lease_revocation(
                    state.clone(),
                    lease.token.clone(),
                    preview_id.clone(),
                    generation.clone(),
                ),
            ),
            wait_for_path_lease_revocation(state, lease.token, preview_id, generation),
        )
        .await;
    }

    if let Some(redirect) = bare_prefix_redirect(&request, &lease.token) {
        return Ok(redirect);
    }

    guard_http_response(
        proxy_path_http(request, &target, &lease),
        wait_for_path_lease_revocation(state, lease.token.clone(), preview_id, generation),
    )
    .await
}

async fn wait_for_path_lease_revocation(
    state: Arc<AppState>,
    token: String,
    preview_id: String,
    generation: String,
) {
    loop {
        if state
            .workspace_preview_leases
            .lookup(&token)
            .await
            .is_none()
        {
            return;
        }
        let record = state
            .workspace_preview_registry
            .get_by_id(&preview_id)
            .await;
        if record.is_none_or(|record| {
            run_generation(&record) != generation
                || !state.workspace_preview_runtime.can_proxy_record(&record)
        }) {
            return;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

const MAX_PROXY_PATH_REWRITE_BYTES: usize = 32 * 1024 * 1024;
pub(super) const MAX_LOOPBACK_RETRY_BODY_BYTES: usize = 2 * 1024 * 1024;
const MAX_PREVIEW_WS_BYTES: usize = 128 * 1024 * 1024;
const PREVIEW_AUTH_FORWARD_HEADER: &str = "x-agena-preview-authorization";

fn is_svg_content_type(value: &HeaderValue) -> bool {
    value
        .to_str()
        .is_ok_and(|raw| raw.trim().to_ascii_lowercase().starts_with("image/svg+xml"))
}

fn is_event_stream_content_type(value: &HeaderValue) -> bool {
    value.to_str().is_ok_and(|raw| {
        raw.trim()
            .to_ascii_lowercase()
            .starts_with("text/event-stream")
    })
}

fn is_subresource_html_fetch(headers: &HeaderMap) -> bool {
    headers
        .get("sec-fetch-dest")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("empty"))
        || headers.contains_key("hx-request")
        || headers
            .get("x-requested-with")
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.trim().eq_ignore_ascii_case("xmlhttprequest"))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SniffedDocumentKind {
    Html,
    Svg,
}

fn sniff_untyped_document(prefix: &[u8]) -> Option<SniffedDocumentKind> {
    let trimmed = prefix
        .iter()
        .position(|b| !b.is_ascii_whitespace() && *b != 0xef && *b != 0xbb && *b != 0xbf)
        .map(|idx| &prefix[idx..])?;
    let head_len = trimmed.len().min(512);
    let head_lower = String::from_utf8_lossy(&trimmed[..head_len]).to_ascii_lowercase();
    let head = head_lower.trim_start();
    if head.starts_with("<svg") || (head.starts_with("<?xml") && head.contains("<svg")) {
        return Some(SniffedDocumentKind::Svg);
    }
    if head.starts_with("<!doctype html")
        || head.starts_with("<html")
        || head.starts_with("<head")
        || head.starts_with("<body")
        || head.starts_with("<script")
        || head.starts_with("<meta")
        || head.starts_with("<title")
    {
        return Some(SniffedDocumentKind::Html);
    }
    None
}

fn strip_conflicting_document_security_headers(headers: &mut HeaderMap) {
    // Opaque-origin (`sandbox` without `allow-same-origin`) documents cannot
    // satisfy upstream `'self'` CSP directives or `COEP: require-corp` iframe
    // restrictions; Agena's own strict opaque sandbox CSP is authoritative here.
    headers.remove(header::X_FRAME_OPTIONS);
    headers.remove(header::CONTENT_SECURITY_POLICY);
    headers.remove("content-security-policy-report-only");
    headers.remove("cross-origin-embedder-policy");
    headers.remove("cross-origin-opener-policy");
}

pub(super) fn alternate_loopback_targets(target: &Url) -> Vec<Url> {
    let mut out = Vec::new();
    let Some(host) = target.host() else {
        return out;
    };
    match host {
        url::Host::Ipv4(ip) if ip == std::net::Ipv4Addr::LOCALHOST => {
            let mut alt = target.clone();
            if alt
                .set_ip_host(std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST))
                .is_ok()
            {
                out.push(alt);
            }
        }
        url::Host::Ipv6(ip) if ip == std::net::Ipv6Addr::LOCALHOST => {
            let mut alt = target.clone();
            if alt
                .set_ip_host(std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST))
                .is_ok()
            {
                out.push(alt);
            }
        }
        url::Host::Domain(domain)
            if domain.eq_ignore_ascii_case("localhost")
                || domain.eq_ignore_ascii_case("ip6-localhost") =>
        {
            for addr in [
                std::net::IpAddr::V6(std::net::Ipv6Addr::LOCALHOST),
                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST),
            ] {
                let mut alt = target.clone();
                if alt.set_ip_host(addr).is_ok() {
                    out.push(alt);
                }
            }
        }
        _ => {}
    }
    out
}

fn cors_preflight_response(request_headers: &HeaderMap) -> Response {
    let mut headers = HeaderMap::new();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, PUT, PATCH, DELETE, HEAD, OPTIONS"),
    );
    let allow_headers = request_headers
        .get(header::ACCESS_CONTROL_REQUEST_HEADERS)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .and_then(|v| HeaderValue::from_str(v).ok())
        .unwrap_or_else(|| HeaderValue::from_static("*"));
    headers.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, allow_headers);
    headers.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("600"),
    );
    headers.insert(
        "cross-origin-resource-policy",
        HeaderValue::from_static("cross-origin"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-store"),
    );
    let mut response = Response::new(Body::empty());
    *response.status_mut() = StatusCode::NO_CONTENT;
    *response.headers_mut() = headers;
    response
}

fn rewrite_proxy_path_request_headers(
    headers: &mut HeaderMap,
    method: &Method,
    target: &Url,
    workbench_origin: &str,
    cookies: Option<&super::static_lease::PreviewCookieJar>,
) {
    for forwarded_name in [
        "x-forwarded-host",
        "x-forwarded-proto",
        "x-forwarded-port",
        "x-forwarded-prefix",
        "x-forwarded-server",
        "x-forwarded-for",
        "x-real-ip",
        "forwarded",
    ] {
        headers.remove(forwarded_name);
    }

    if let Some(app_auth) = headers.remove(PREVIEW_AUTH_FORWARD_HEADER) {
        headers.insert(header::AUTHORIZATION, app_auth);
    }

    let target_origin = target.origin().ascii_serialization();
    let should_rewrite_origin = headers
        .get(header::ORIGIN)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|raw| {
            raw.eq_ignore_ascii_case("null") || raw.eq_ignore_ascii_case(workbench_origin)
        });
    if should_rewrite_origin && let Ok(value) = HeaderValue::from_str(&target_origin) {
        headers.insert(header::ORIGIN, value);
    }

    let should_rewrite_fetch_site = headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|raw| {
            (should_rewrite_origin || !headers.contains_key(header::ORIGIN))
                && (raw.eq_ignore_ascii_case("cross-site") || raw.eq_ignore_ascii_case("same-site"))
        });
    if should_rewrite_fetch_site {
        headers.insert("sec-fetch-site", HeaderValue::from_static("same-origin"));
    }

    let referer_from_workbench = headers
        .get(header::REFERER)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|raw| raw.starts_with(workbench_origin));
    let is_state_changing = matches!(
        *method,
        Method::POST | Method::PUT | Method::PATCH | Method::DELETE
    );
    if referer_from_workbench
        || (should_rewrite_origin && is_state_changing && !headers.contains_key(header::REFERER))
    {
        if let Ok(target_ref) = HeaderValue::from_str(target.as_str()) {
            headers.insert(header::REFERER, target_ref);
        } else {
            headers.remove(header::REFERER);
        }
    }

    if let Some(jar) = cookies
        && let Some(cookie_val) = jar.cookie_header_value()
    {
        headers.insert(header::COOKIE, cookie_val);
    }
}

enum BufferedOrStreamBody {
    Buffered(Vec<u8>),
    OversizedStream(Body),
}

async fn read_bounded_rewrite_body(
    mut upstream: reqwest::Response,
    initial_prefix: Vec<u8>,
    max_bytes: usize,
    timeout: Duration,
) -> ApiResult<BufferedOrStreamBody> {
    let mut bytes = initial_prefix;
    let deadline = tokio::time::Instant::now() + timeout;
    while let Some(chunk) = tokio::time::timeout_at(deadline, upstream.chunk())
        .await
        .map_err(|_| AppError::bad_gateway("preview upstream response body timed out"))?
        .map_err(|err| {
            AppError::bad_gateway(format!("failed to read preview upstream response: {err}"))
        })?
    {
        if bytes.len().saturating_add(chunk.len()) > max_bytes {
            let prefix_bytes = axum::body::Bytes::from(bytes);
            let stream = futures_util::stream::iter([
                Ok::<_, reqwest::Error>(prefix_bytes),
                Ok::<_, reqwest::Error>(chunk),
            ])
            .chain(upstream.bytes_stream());
            return Ok(BufferedOrStreamBody::OversizedStream(Body::from_stream(
                stream,
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(BufferedOrStreamBody::Buffered(bytes))
}

async fn proxy_path_http(
    request: Request<Body>,
    target: &Url,
    lease: &PreviewPathLease,
) -> ApiResult<Response> {
    let (parts, body) = request.into_parts();
    if parts.method == Method::OPTIONS
        && parts
            .headers
            .contains_key(header::ACCESS_CONTROL_REQUEST_METHOD)
    {
        return Ok(cors_preflight_response(&parts.headers));
    }
    let (allow_self_signed, direct_cookies) = match &lease.target {
        PreviewLeaseTarget::DirectUpstream { cookies, .. }
        | PreviewLeaseTarget::ProxyUpstream { cookies, .. } => (true, Some(cookies.as_ref())),
        PreviewLeaseTarget::StaticDir { .. } => (false, None),
    };
    let http_client = if allow_self_signed {
        direct_upstream_client()?
    } else {
        client()?
    };
    let proxy_base_path = format!("/_preview/{}/", lease.token);
    let rel_path = parts
        .uri
        .path()
        .strip_prefix(&proxy_base_path)
        .map(str::to_owned);
    let is_head = parts.method == Method::HEAD;
    let skip_shim_for_request = is_subresource_html_fetch(&parts.headers);

    let content_len = parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let has_chunked_te = parts.headers.contains_key(header::TRANSFER_ENCODING);
    let is_bodyless_method = matches!(
        parts.method,
        Method::GET | Method::HEAD | Method::OPTIONS | Method::DELETE
    ) && content_len == 0
        && !has_chunked_te;

    let build_headers_for = |effective_target: &Url| {
        let mut h = super::routes::filtered_request_headers(&parts.headers);
        rewrite_proxy_path_request_headers(
            &mut h,
            &parts.method,
            effective_target,
            &lease.workbench_origin,
            direct_cookies,
        );
        // Request uncompressed bodies so HTML/CSS/JS root-URL rewriting is not bypassed.
        h.insert(
            header::ACCEPT_ENCODING,
            HeaderValue::from_static("identity"),
        );
        h
    };

    let mut effective_target =
        direct_cookies.map_or_else(|| target.clone(), |jar| jar.preferred_target(target));
    let fallback_targets = alternate_loopback_targets(&effective_target);
    let can_buffer_for_loopback_retry = !fallback_targets.is_empty()
        && !has_chunked_te
        && content_len <= MAX_LOOPBACK_RETRY_BODY_BYTES as u64;

    let upstream = if is_bodyless_method || can_buffer_for_loopback_retry {
        let buffered_body = if is_bodyless_method {
            axum::body::Bytes::new()
        } else {
            tokio::time::timeout(
                Duration::from_secs(15),
                axum::body::to_bytes(body, MAX_LOOPBACK_RETRY_BODY_BYTES),
            )
            .await
            .map_err(|_| {
                AppError::bad_gateway(
                    "preview upstream upload or response headers made no progress before the timeout",
                )
            })?
            .map_err(|err| {
                AppError::bad_request(format!("failed to read preview request body: {err}"))
            })?
        };

        let send_attempt = |attempt_target: &Url, payload: axum::body::Bytes| {
            let attempt_url =
                build_proxy_target_url(attempt_target, rel_path.as_deref(), parts.uri.query());
            let mut req = http_client
                .request(parts.method.clone(), attempt_url)
                .headers(build_headers_for(attempt_target));
            if !is_bodyless_method {
                req = req
                    .header(header::CONTENT_LENGTH, payload.len())
                    .body(payload);
            }
            req.send()
        };

        match tokio::time::timeout(
            Duration::from_secs(15),
            send_attempt(&effective_target, buffered_body.clone()),
        )
        .await
        {
            Ok(Ok(resp)) => {
                if let Some(jar) = direct_cookies {
                    jar.record_reachable_target(&effective_target);
                }
                resp
            }
            Ok(Err(err)) if err.is_connect() && !fallback_targets.is_empty() => {
                let mut connected = None;
                for alt_target in fallback_targets {
                    if let Ok(Ok(resp)) = tokio::time::timeout(
                        Duration::from_secs(15),
                        send_attempt(&alt_target, buffered_body.clone()),
                    )
                    .await
                    {
                        effective_target = alt_target;
                        if let Some(jar) = direct_cookies {
                            jar.record_reachable_target(&effective_target);
                        }
                        connected = Some(resp);
                        break;
                    }
                }
                match connected {
                    Some(resp) => resp,
                    None => {
                        return Err(AppError::bad_gateway(format!(
                            "preview upstream unavailable: {err}"
                        )));
                    }
                }
            }
            Ok(Err(err)) => {
                return Err(AppError::bad_gateway(format!(
                    "preview upstream unavailable: {err}"
                )));
            }
            Err(_) => {
                return Err(AppError::bad_gateway(
                    "preview upstream upload or response headers made no progress before the timeout",
                ));
            }
        }
    } else {
        let upstream_url =
            build_proxy_target_url(&effective_target, rel_path.as_deref(), parts.uri.query());
        let mut req = http_client
            .request(parts.method.clone(), upstream_url)
            .headers(build_headers_for(&effective_target));
        if let Some(length) = parts.headers.get(header::CONTENT_LENGTH)
            && !hop_header(&header::CONTENT_LENGTH, &parts.headers)
        {
            req = req.header(header::CONTENT_LENGTH, length);
        }
        let resp = send_proxy_request(req, body).await?;
        if let Some(jar) = direct_cookies {
            jar.record_reachable_target(&effective_target);
        }
        resp
    };

    let status = StatusCode::from_u16(upstream.status().as_u16())
        .map_err(|error| AppError::internal(error.to_string()))?;
    let final_upstream_url = upstream.url().clone();
    let upstream_headers = upstream.headers().clone();

    if let Some(jar) = direct_cookies {
        jar.record_response_headers(&upstream_headers);
    }

    let can_rewrite = !is_head
        && !matches!(
            status,
            StatusCode::NO_CONTENT | StatusCode::NOT_MODIFIED | StatusCode::PARTIAL_CONTENT
        )
        && !upstream_headers.contains_key(header::CONTENT_RANGE)
        && upstream_headers
            .get_all(header::CONTENT_ENCODING)
            .iter()
            .all(|value| {
                value
                    .to_str()
                    .is_ok_and(|value| value.eq_ignore_ascii_case("identity"))
            });

    let mut response_headers = HeaderMap::new();
    super::routes::copy_safe_response_headers(&upstream_headers, &mut response_headers);
    if let Some(value) = upstream_headers
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|raw| {
            super::routes::try_rewrite_location_header_for_request(
                raw,
                Some(&final_upstream_url),
                &proxy_base_path,
                &effective_target,
            )
        })
        .and_then(|rewritten| HeaderValue::from_str(&rewritten).ok())
    {
        response_headers.insert(header::LOCATION, value);
    }

    let mut upstream = upstream;
    let mut initial_prefix = Vec::new();
    let content_type = upstream_headers.get(header::CONTENT_TYPE);
    let mut is_html = content_type.is_some_and(super::routes::is_html_content_type);
    let mut is_svg = content_type.is_some_and(is_svg_content_type);
    let is_css = content_type.is_some_and(super::routes::is_css_content_type);
    let is_js = content_type.is_some_and(super::routes::is_js_content_type);
    let is_event_stream = content_type.is_some_and(is_event_stream_content_type);
    let mut is_text_html = content_type.is_some_and(|value| {
        value
            .to_str()
            .is_ok_and(|raw| raw.trim().to_ascii_lowercase().starts_with("text/html"))
    });

    if content_type.is_none()
        && can_rewrite
        && let Some(first_chunk) = tokio::time::timeout(Duration::from_secs(15), upstream.chunk())
            .await
            .map_err(|_| AppError::bad_gateway("preview upstream response body timed out"))?
            .map_err(|err| {
                AppError::bad_gateway(format!("failed to read preview upstream response: {err}"))
            })?
    {
        match sniff_untyped_document(&first_chunk) {
            Some(SniffedDocumentKind::Html) => {
                is_html = true;
                is_text_html = true;
                response_headers.insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("text/html; charset=utf-8"),
                );
            }
            Some(SniffedDocumentKind::Svg) => {
                is_svg = true;
                response_headers.insert(
                    header::CONTENT_TYPE,
                    HeaderValue::from_static("image/svg+xml"),
                );
            }
            None => {}
        }
        initial_prefix.extend_from_slice(&first_chunk);
    }

    if is_html || is_svg {
        strip_conflicting_document_security_headers(&mut response_headers);
        apply_opaque_document_headers(&mut response_headers, &lease.workbench_origin);
    } else {
        apply_subresource_headers(&mut response_headers);
        if content_type.is_none() {
            // Untyped non-HTML responses still receive sandbox CSP defensively in
            // case a browser opens the URL directly as a top-level document.
            apply_opaque_document_headers(&mut response_headers, &lease.workbench_origin);
        }
        if is_event_stream {
            response_headers.insert("x-accel-buffering", HeaderValue::from_static("no"));
        }
    }

    let should_rewrite_html = can_rewrite && is_html;
    let should_rewrite_css = can_rewrite && is_css;
    let should_rewrite_js = can_rewrite && is_js;

    if should_rewrite_html || should_rewrite_css || should_rewrite_js {
        match read_bounded_rewrite_body(
            upstream,
            initial_prefix,
            MAX_PROXY_PATH_REWRITE_BYTES,
            Duration::from_secs(15),
        )
        .await?
        {
            BufferedOrStreamBody::Buffered(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                let rewritten = if should_rewrite_html {
                    let rewritten = super::routes::rewrite_html_proxy_root_urls_for_target(
                        &text,
                        &proxy_base_path,
                        Some(&effective_target),
                    );
                    if is_text_html && !status.is_redirection() && !skip_shim_for_request {
                        inject_proxy_runtime_shim(
                            &rewritten,
                            &proxy_base_path,
                            effective_target.as_str(),
                        )
                    } else {
                        rewritten
                    }
                } else if should_rewrite_css {
                    super::routes::rewrite_css_proxy_root_urls_for_target(
                        &text,
                        &proxy_base_path,
                        Some(&effective_target),
                    )
                } else {
                    super::routes::rewrite_js_proxy_root_urls_for_target(
                        &text,
                        &proxy_base_path,
                        Some(&effective_target),
                    )
                };
                response_headers.remove(header::CONTENT_LENGTH);
                response_headers.remove(header::ETAG);
                response_headers.remove(header::LAST_MODIFIED);
                let mut response = Response::new(Body::from(rewritten));
                *response.status_mut() = status;
                *response.headers_mut() = response_headers;
                return Ok(response);
            }
            BufferedOrStreamBody::OversizedStream(stream_body) => {
                let mut response = Response::new(stream_body);
                *response.status_mut() = status;
                *response.headers_mut() = response_headers;
                return Ok(response);
            }
        }
    }

    let body_out = if initial_prefix.is_empty() {
        Body::from_stream(upstream.bytes_stream())
    } else {
        let prefix = axum::body::Bytes::from(initial_prefix);
        Body::from_stream(
            futures_util::stream::once(async move { Ok::<_, reqwest::Error>(prefix) })
                .chain(upstream.bytes_stream()),
        )
    };
    let mut response = Response::new(body_out);
    *response.status_mut() = status;
    *response.headers_mut() = response_headers;
    Ok(response)
}

fn preview_ws_config() -> tokio_tungstenite::tungstenite::protocol::WebSocketConfig {
    tokio_tungstenite::tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(MAX_PREVIEW_WS_BYTES))
        .max_frame_size(Some(MAX_PREVIEW_WS_BYTES))
}

pub(super) async fn connect_preview_ws_upstream(
    request: tokio_tungstenite::tungstenite::handshake::client::Request,
    allow_self_signed: bool,
) -> Result<
    (
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        tokio_tungstenite::tungstenite::handshake::client::Response,
    ),
    tokio_tungstenite::tungstenite::Error,
> {
    let ws_cfg = Some(preview_ws_config());
    if allow_self_signed {
        let connector = direct_upstream_ws_connector();
        tokio_tungstenite::connect_async_tls_with_config(request, ws_cfg, false, Some(connector))
            .await
    } else {
        tokio_tungstenite::connect_async_with_config(request, ws_cfg, false).await
    }
}

async fn proxy_path_websocket(
    state: Arc<AppState>,
    request: Request<Body>,
    target: Url,
    lease: PreviewPathLease,
    revoked: impl Future<Output = ()> + Send + 'static,
) -> ApiResult<Response> {
    let (mut parts, _) = request.into_parts();
    let (allow_self_signed, direct_cookies) = match &lease.target {
        PreviewLeaseTarget::DirectUpstream { cookies, .. }
        | PreviewLeaseTarget::ProxyUpstream { cookies, .. } => (true, Some(cookies.clone())),
        PreviewLeaseTarget::StaticDir { .. } => (false, None),
    };
    let proxy_base_path = format!("/_preview/{}/", lease.token);
    let rel_path = parts
        .uri
        .path()
        .strip_prefix(&proxy_base_path)
        .map(str::to_owned);

    let build_ws_req = |effective_target: &Url| -> ApiResult<_> {
        let upstream_url =
            websocket_target_url(effective_target, rel_path.as_deref(), parts.uri.query());
        let mut upstream_request = upstream_url
            .as_str()
            .into_client_request()
            .map_err(|error| AppError::bad_request(error.to_string()))?;
        super::routes::apply_filtered_websocket_headers(
            upstream_request.headers_mut(),
            &parts.headers,
        )?;
        rewrite_proxy_path_request_headers(
            upstream_request.headers_mut(),
            &Method::GET,
            effective_target,
            &lease.workbench_origin,
            direct_cookies.as_deref(),
        );
        Ok(upstream_request)
    };

    let preferred_initial = direct_cookies
        .as_deref()
        .map_or_else(|| target.clone(), |jar| jar.preferred_target(&target));
    let primary_req = build_ws_req(&preferred_initial)?;
    let mut alt_reqs = Vec::new();
    for alt_target in alternate_loopback_targets(&preferred_initial) {
        alt_reqs.push((alt_target.clone(), build_ws_req(&alt_target)?));
    }

    let websocket = WebSocketUpgrade::from_request_parts(&mut parts, &state)
        .await
        .map_err(|error| {
            AppError::bad_request(format!("invalid preview websocket upgrade: {error}"))
        })?
        .max_message_size(MAX_PREVIEW_WS_BYTES)
        .max_frame_size(MAX_PREVIEW_WS_BYTES);

    let (winning_target, ws_connected) = tokio::time::timeout(Duration::from_secs(10), async {
        match connect_preview_ws_upstream(primary_req, allow_self_signed).await {
            Ok(pair) => Ok((preferred_initial, pair)),
            Err(primary_err) => {
                if matches!(primary_err, tokio_tungstenite::tungstenite::Error::Io(_)) {
                    for (alt_target, alt_req) in alt_reqs {
                        if let Ok(pair) =
                            connect_preview_ws_upstream(alt_req, allow_self_signed).await
                        {
                            return Ok((alt_target, pair));
                        }
                    }
                }
                Err(primary_err)
            }
        }
    })
    .await
    .map_err(|_| AppError::bad_gateway("preview websocket connection timed out"))?
    .map_err(|error| AppError::bad_gateway(format!("preview websocket unavailable: {error}")))?;

    let (upstream_socket, upstream_response) = ws_connected;
    if let Some(jar) = direct_cookies.as_deref() {
        jar.record_reachable_target(&winning_target);
        jar.record_response_headers(upstream_response.headers());
    }
    let websocket = if let Some(protocol) = upstream_response
        .headers()
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        websocket.protocols([protocol.to_string()])
    } else {
        websocket
    };
    let ancestors = format!("'self' {}", lease.workbench_origin);
    let mut response = websocket
        .on_upgrade(move |socket| async move {
            let bridge = super::routes::bridge_websocket(socket, upstream_socket);
            tokio::select! { _ = bridge => {}, _ = revoked => {} }
        })
        .into_response();
    apply_frame_headers(response.headers_mut(), &ancestors, true);
    Ok(response)
}

async fn proxy(state: Arc<AppState>, host: &str, request: Request<Body>) -> ApiResult<Response> {
    let grant = state
        .workspace_preview_access
        .lookup(host)
        .await
        .ok_or_else(|| {
            AppError::forbidden("preview access expired or was revoked; reopen the preview")
        })?;
    let record = state
        .workspace_preview_registry
        .get_by_id(&grant.preview_id)
        .await
        .ok_or_else(|| AppError::not_found("preview session no longer exists"))?;
    if run_generation(&record) != grant.generation
        || !state.workspace_preview_runtime.can_proxy_record(&record)
    {
        state.workspace_preview_access.revoke_host(host).await;
        return Err(AppError::conflict(
            "preview run changed; reopen the preview",
        ));
    }
    let target = state.workspace_preview_access.validate_record(&record)?;
    if request.method() == Method::GET
        && request
            .headers()
            .get(header::UPGRADE)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v.eq_ignore_ascii_case("websocket"))
    {
        return guard_http_response(
            proxy_websocket(state.clone(), request, target, grant.clone()),
            wait_for_revocation(state, grant),
        )
        .await;
    }
    guard_http_response(
        proxy_http(request, &target, &grant),
        wait_for_revocation(state, grant.clone()),
    )
    .await
}

/// The same lease covers waiting for response headers and reading the body.
/// Dropping a revoked response also drops its upstream stream; SSE and long
/// downloads must not outlive the capability that authorized the request.
pub(super) async fn guard_http_response(
    response: impl Future<Output = ApiResult<Response>>,
    revoked: impl Future<Output = ()> + Send + 'static,
) -> ApiResult<Response> {
    let mut revoked = Box::pin(revoked);
    let response = tokio::select! {
        biased;
        _ = &mut revoked => return Err(AppError::forbidden("preview access expired or was revoked; reopen the preview")),
        response = response => response?,
    };
    let (parts, body) = response.into_parts();
    Ok(Response::from_parts(
        parts,
        Body::from_stream(body.into_data_stream().take_until(revoked)),
    ))
}

async fn wait_for_revocation(state: Arc<AppState>, grant: PreviewGrant) {
    loop {
        let host = grant.origin.host_str().unwrap_or_default();
        if state.workspace_preview_access.lookup(host).await.is_none() {
            return;
        }
        let record = state
            .workspace_preview_registry
            .get_by_id(&grant.preview_id)
            .await;
        if record.is_none_or(|record| {
            run_generation(&record) != grant.generation
                || !state.workspace_preview_runtime.can_proxy_record(&record)
        }) {
            return;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

fn client() -> ApiResult<&'static reqwest::Client> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(3))
                .build()
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(|error| AppError::internal(format!("build preview client: {error}")))
}

fn direct_upstream_client() -> ApiResult<&'static reqwest::Client> {
    static DIRECT_CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    DIRECT_CLIENT
        .get_or_init(|| {
            reqwest::Client::builder()
                .no_proxy()
                .danger_accept_invalid_certs(true)
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(3))
                .build()
                .map_err(|error| error.to_string())
        })
        .as_ref()
        .map_err(|error| AppError::internal(format!("build direct preview client: {error}")))
}

#[derive(Debug)]
struct DirectUpstreamCertVerifier;

impl rustls::client::danger::ServerCertVerifier for DirectUpstreamCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &rustls::pki_types::CertificateDer<'_>,
        _intermediates: &[rustls::pki_types::CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &rustls::pki_types::CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        vec![
            rustls::SignatureScheme::RSA_PKCS1_SHA256,
            rustls::SignatureScheme::ECDSA_NISTP256_SHA256,
            rustls::SignatureScheme::RSA_PKCS1_SHA384,
            rustls::SignatureScheme::ECDSA_NISTP384_SHA384,
            rustls::SignatureScheme::RSA_PKCS1_SHA512,
            rustls::SignatureScheme::ECDSA_NISTP521_SHA512,
            rustls::SignatureScheme::RSA_PSS_SHA256,
            rustls::SignatureScheme::RSA_PSS_SHA384,
            rustls::SignatureScheme::RSA_PSS_SHA512,
            rustls::SignatureScheme::ED25519,
            rustls::SignatureScheme::ED448,
        ]
    }
}

fn direct_upstream_ws_connector() -> tokio_tungstenite::Connector {
    static CONFIG: OnceLock<Arc<rustls::ClientConfig>> = OnceLock::new();
    let cfg = CONFIG
        .get_or_init(|| {
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let config = rustls::ClientConfig::builder_with_provider(provider)
                .with_safe_default_protocol_versions()
                .expect("valid default TLS versions")
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(DirectUpstreamCertVerifier))
                .with_no_client_auth();
            Arc::new(config)
        })
        .clone();
    tokio_tungstenite::Connector::Rustls(cfg)
}

pub(super) async fn send_proxy_request(
    request: reqwest::RequestBuilder,
    body: Body,
) -> ApiResult<reqwest::Response> {
    send_proxy_request_with_idle_timeout(request, body, Duration::from_secs(15)).await
}

async fn send_proxy_request_with_idle_timeout(
    request: reqwest::RequestBuilder,
    body: Body,
    timeout: Duration,
) -> ApiResult<reqwest::Response> {
    let (progress, mut progress_rx) = tokio::sync::watch::channel(tokio::time::Instant::now());
    let body = futures_util::stream::unfold(
        (body.into_data_stream(), progress),
        |(mut stream, progress)| async move {
            let chunk = stream.next().await?;
            progress.send_replace(tokio::time::Instant::now());
            Some((chunk, (stream, progress)))
        },
    );
    let response = request.body(reqwest::Body::wrap_stream(body)).send();
    let deadline = tokio::time::sleep(timeout);
    tokio::pin!(response, deadline);
    let mut uploading = true;
    loop {
        tokio::select! {
            biased;
            response = &mut response => return response.map_err(|error| {
                AppError::bad_gateway(format!("preview upstream unavailable: {error}"))
            }),
            progress = progress_rx.changed(), if uploading => {
                // Closing the sender means the request body finished (or the
                // transport stopped consuming it). Start the response-header
                // budget then, rather than charging a long upload against it.
                let activity = if progress.is_ok() {
                    *progress_rx.borrow_and_update()
                } else {
                    uploading = false;
                    tokio::time::Instant::now()
                };
                deadline.as_mut().reset(activity + timeout);
            },
            _ = &mut deadline => return Err(AppError::bad_gateway(
                "preview upstream upload or response headers made no progress before the timeout",
            )),
        }
    }
}

pub(super) fn hop_header(name: &HeaderName, source: &HeaderMap) -> bool {
    let key = name.as_str();
    matches!(
        key,
        "connection"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    ) || source
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(','))
        .any(|v| v.trim().eq_ignore_ascii_case(key))
}

fn request_headers(
    source: &HeaderMap,
    target: &Url,
    grant: &PreviewGrant,
    websocket: bool,
) -> HeaderMap {
    let mut headers = HeaderMap::new();
    for (name, value) in source {
        if hop_header(name, source)
            || name == header::HOST
            || name == header::ACCEPT_ENCODING
            || (websocket
                && matches!(
                    name.as_str(),
                    "sec-websocket-key"
                        | "sec-websocket-version"
                        | "sec-websocket-accept"
                        | "sec-websocket-extensions"
                ))
        {
            continue;
        }
        // Origin checks inside dev servers should see their own origin. Do not
        // rewrite foreign origins, which may be part of the app's CSRF checks.
        if name == header::ORIGIN
            && value.to_str().ok() == Some(grant.origin.origin().ascii_serialization().as_str())
        {
            if let Ok(value) = HeaderValue::from_str(&target.origin().ascii_serialization()) {
                headers.append(name.clone(), value);
            }
        } else {
            headers.append(name.clone(), value.clone());
        }
    }
    headers
}

fn isolate_cookie(value: &str, target: &Url) -> String {
    let mut parts = value.split(';');
    // The first part is a cookie pair, not an attribute. A cookie named
    // `domain` or `path` is valid and must not disappear during isolation.
    let mut result = vec![parts.next().unwrap_or_default().trim().to_owned()];
    let base = target.path().trim_end_matches('/');
    for part in parts.map(str::trim) {
        let (name, value) = part.split_once('=').unwrap_or((part, ""));
        if name.trim().eq_ignore_ascii_case("domain") {
            continue;
        }
        if name.trim().eq_ignore_ascii_case("path") && !base.is_empty() {
            let path = value.trim();
            if path == base
                || path == format!("{base}/")
                || base.strip_prefix(path).is_some_and(|rest| {
                    path.starts_with('/') && (path.ends_with('/') || rest.starts_with('/'))
                })
            {
                result.push("Path=/".to_owned());
                continue;
            }
            if let Some(relative) = path.strip_prefix(&format!("{base}/")) {
                result.push(format!("Path=/{relative}"));
                continue;
            }
        }
        result.push(part.to_owned());
    }
    result.join("; ")
}

pub(crate) fn apply_frame_headers(headers: &mut HeaderMap, ancestors: &str, opaque_sandbox: bool) {
    let policies: Vec<String> = headers
        .get_all(header::CONTENT_SECURITY_POLICY)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .map(|value| {
            value
                .split(';')
                .map(str::trim)
                .filter(|directive| {
                    !directive.is_empty()
                        && !directive
                            .split_whitespace()
                            .next()
                            .is_some_and(|name| name.eq_ignore_ascii_case("frame-ancestors"))
                })
                .collect::<Vec<_>>()
                .join("; ")
        })
        .collect();
    headers.remove(header::X_FRAME_OPTIONS);
    headers.remove(header::CONTENT_SECURITY_POLICY);
    for policy in policies {
        if !policy.is_empty()
            && let Ok(value) = HeaderValue::from_str(&policy)
        {
            headers.append(header::CONTENT_SECURITY_POLICY, value);
        }
    }
    let mut policy = format!("frame-ancestors {ancestors}");
    if opaque_sandbox {
        policy.push_str("; sandbox allow-scripts allow-forms allow-downloads");
    }
    if let Ok(value) = HeaderValue::from_str(&policy) {
        headers.append(header::CONTENT_SECURITY_POLICY, value);
    }
    headers.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
}

fn apply_browser_policy(headers: &mut HeaderMap, grant: &PreviewGrant) {
    if !grant.browser_only {
        return;
    }
    let mut websocket = grant.origin.clone();
    let _ = websocket.set_scheme(if grant.origin.scheme() == "https" {
        "wss"
    } else {
        "ws"
    });
    // CDP Fetch interception does not cover every WebSocket handshake. Enforce
    // the managed-preview boundary in the browser too, including child contexts
    // and popups that could otherwise create an unattached CDP target.
    let policy = format!(
        "connect-src 'self' {}; frame-src 'self'; worker-src 'self' blob:; sandbox allow-scripts allow-forms allow-same-origin allow-downloads",
        websocket.origin().ascii_serialization()
    );
    if let Ok(value) = HeaderValue::from_str(&policy) {
        headers.append(header::CONTENT_SECURITY_POLICY, value);
    }
}

fn rewrite_location(
    raw: &str,
    request_url: &Url,
    target: &Url,
    preview_origin: &Url,
) -> Option<String> {
    // Relative redirects are relative to the requested resource, not the app
    // root. Strip a configured upstream base path once when mapping it back.
    let resolved = request_url.join(raw).ok()?;
    if resolved.origin() != target.origin()
        && !super::routes::is_same_loopback_origin(&resolved, target)
    {
        return None;
    }
    let base = target.path().trim_end_matches('/');
    let path = if base.is_empty() {
        resolved.path()
    } else if resolved.path() == base {
        "/"
    } else {
        resolved.path().strip_prefix(&format!("{base}/"))?
    };
    let mut result = preview_origin.clone();
    result.set_path(path);
    result.set_query(resolved.query());
    result.set_fragment(resolved.fragment());
    Some(result.to_string())
}

async fn proxy_http(
    request: Request<Body>,
    target: &Url,
    grant: &PreviewGrant,
) -> ApiResult<Response> {
    let (parts, body) = request.into_parts();
    let http_client = if grant.browser_only {
        client()?
    } else {
        direct_upstream_client()?
    };
    let rel_path = Some(parts.uri.path().trim_start_matches('/'));
    let content_len = parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let has_chunked_te = parts.headers.contains_key(header::TRANSFER_ENCODING);
    let is_bodyless_method = matches!(
        parts.method,
        Method::GET | Method::HEAD | Method::OPTIONS | Method::DELETE
    ) && content_len == 0
        && !has_chunked_te;
    let fallback_targets = if grant.browser_only {
        Vec::new()
    } else {
        alternate_loopback_targets(target)
    };
    let can_buffer_for_loopback_retry = !fallback_targets.is_empty()
        && !has_chunked_te
        && content_len <= MAX_LOOPBACK_RETRY_BODY_BYTES as u64;

    let mut effective_target = target.clone();
    // Uploads reset an inactivity deadline; response bodies, including SSE,
    // remain streamed without a blanket response-duration limit.
    let upstream = if !fallback_targets.is_empty()
        && (is_bodyless_method || can_buffer_for_loopback_retry)
    {
        let buffered_body = if is_bodyless_method {
            axum::body::Bytes::new()
        } else {
            tokio::time::timeout(
                Duration::from_secs(15),
                axum::body::to_bytes(body, MAX_LOOPBACK_RETRY_BODY_BYTES),
            )
            .await
            .map_err(|_| {
                AppError::bad_gateway(
                    "preview upstream upload or response headers made no progress before the timeout",
                )
            })?
            .map_err(|err| {
                AppError::bad_request(format!("failed to read preview request body: {err}"))
            })?
        };
        let send_attempt = |attempt_target: &Url, payload: axum::body::Bytes| {
            let attempt_url = build_proxy_target_url(attempt_target, rel_path, parts.uri.query());
            let mut req = http_client
                .request(parts.method.clone(), attempt_url)
                .headers(request_headers(
                    &parts.headers,
                    attempt_target,
                    grant,
                    false,
                ));
            if !is_bodyless_method {
                req = req
                    .header(header::CONTENT_LENGTH, payload.len())
                    .body(payload);
            }
            req.send()
        };
        match tokio::time::timeout(
            Duration::from_secs(15),
            send_attempt(&effective_target, buffered_body.clone()),
        )
        .await
        {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) if err.is_connect() => {
                let mut connected = None;
                for alt in fallback_targets {
                    if let Ok(Ok(resp)) = tokio::time::timeout(
                        Duration::from_secs(15),
                        send_attempt(&alt, buffered_body.clone()),
                    )
                    .await
                    {
                        effective_target = alt;
                        connected = Some(resp);
                        break;
                    }
                }
                match connected {
                    Some(resp) => resp,
                    None => {
                        return Err(AppError::bad_gateway(format!(
                            "preview upstream unavailable: {err}"
                        )));
                    }
                }
            }
            Ok(Err(err)) => {
                return Err(AppError::bad_gateway(format!(
                    "preview upstream unavailable: {err}"
                )));
            }
            Err(_) => {
                return Err(AppError::bad_gateway(
                    "preview upstream upload or response headers made no progress before the timeout",
                ));
            }
        }
    } else {
        let upstream_url = build_proxy_target_url(&effective_target, rel_path, parts.uri.query());
        let mut request = http_client
            .request(parts.method, upstream_url)
            .headers(request_headers(
                &parts.headers,
                &effective_target,
                grant,
                false,
            ));
        if let Some(length) = parts.headers.get(header::CONTENT_LENGTH)
            && !hop_header(&header::CONTENT_LENGTH, &parts.headers)
        {
            request = request.header(header::CONTENT_LENGTH, length);
        }
        send_proxy_request(request, body).await?
    };
    let status = StatusCode::from_u16(upstream.status().as_u16())
        .map_err(|error| AppError::internal(error.to_string()))?;
    let source = upstream.headers();
    let mut headers = HeaderMap::new();
    for (name, value) in source {
        if hop_header(name, source) {
            continue;
        }
        if name == header::SET_COOKIE {
            if let Ok(raw) = value.to_str()
                && let Ok(value) = HeaderValue::from_str(&isolate_cookie(raw, &effective_target))
            {
                headers.append(name.clone(), value);
            }
        } else if name == header::LOCATION {
            let rewritten = value.to_str().ok().and_then(|raw| {
                rewrite_location(raw, upstream.url(), &effective_target, &grant.origin)
            });
            if let Some(value) = rewritten.and_then(|value| HeaderValue::from_str(&value).ok()) {
                headers.append(name.clone(), value);
            } else {
                headers.append(name.clone(), value.clone());
            }
        } else {
            headers.append(name.clone(), value.clone());
        }
    }
    apply_frame_headers(
        &mut headers,
        &format!("'self' {}", grant.workbench_origin),
        false,
    );
    apply_browser_policy(&mut headers, grant);
    let mut response = Response::new(Body::from_stream(upstream.bytes_stream()));
    *response.status_mut() = status;
    *response.headers_mut() = headers;
    Ok(response)
}

async fn proxy_websocket(
    state: Arc<AppState>,
    request: Request<Body>,
    target: Url,
    grant: PreviewGrant,
) -> ApiResult<Response> {
    let (mut parts, _) = request.into_parts();
    let allow_self_signed = !grant.browser_only;
    let build_ws_req = |attempt_target: &Url| -> ApiResult<_> {
        let mut upstream = build_proxy_target_url(
            attempt_target,
            Some(parts.uri.path().trim_start_matches('/')),
            parts.uri.query(),
        );
        upstream
            .set_scheme(if attempt_target.scheme() == "https" {
                "wss"
            } else {
                "ws"
            })
            .map_err(|_| AppError::bad_request("invalid preview websocket scheme"))?;
        let mut upstream_request = upstream
            .as_str()
            .into_client_request()
            .map_err(|error| AppError::bad_request(error.to_string()))?;
        for (name, value) in &request_headers(&parts.headers, attempt_target, &grant, true) {
            upstream_request
                .headers_mut()
                .append(name.clone(), value.clone());
        }
        Ok(upstream_request)
    };
    let primary_req = build_ws_req(&target)?;
    let mut alt_reqs = Vec::new();
    if !grant.browser_only {
        for alt_target in alternate_loopback_targets(&target) {
            alt_reqs.push((alt_target.clone(), build_ws_req(&alt_target)?));
        }
    }
    let websocket = WebSocketUpgrade::from_request_parts(&mut parts, &state)
        .await
        .map_err(|error| {
            AppError::bad_request(format!("invalid preview websocket upgrade: {error}"))
        })?
        .max_message_size(MAX_PREVIEW_WS_BYTES)
        .max_frame_size(MAX_PREVIEW_WS_BYTES);
    let (winning_target, (upstream_socket, upstream_response)) =
        tokio::time::timeout(Duration::from_secs(10), async {
            match connect_preview_ws_upstream(primary_req, allow_self_signed).await {
                Ok(pair) => Ok((target.clone(), pair)),
                Err(primary_err) => {
                    if matches!(primary_err, tokio_tungstenite::tungstenite::Error::Io(_)) {
                        for (alt_target, alt_req) in alt_reqs {
                            if let Ok(pair) =
                                connect_preview_ws_upstream(alt_req, allow_self_signed).await
                            {
                                return Ok((alt_target, pair));
                            }
                        }
                    }
                    Err(primary_err)
                }
            }
        })
        .await
        .map_err(|_| AppError::bad_gateway("preview websocket connection timed out"))?
        .map_err(|error| {
            AppError::bad_gateway(format!("preview websocket unavailable: {error}"))
        })?;
    let websocket = if let Some(protocol) = upstream_response
        .headers()
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|v| v.to_str().ok())
    {
        websocket.protocols([protocol.to_string()])
    } else {
        websocket
    };
    let ancestors = format!("'self' {}", grant.workbench_origin);
    let cookie_target = winning_target;
    let mut response = websocket
        .on_upgrade(move |socket| async move {
            let bridge = super::routes::bridge_websocket(socket, upstream_socket);
            let revoked = wait_for_revocation(state, grant);
            tokio::select! { _ = bridge => {}, _ = revoked => {} }
        })
        .into_response();
    for cookie in upstream_response.headers().get_all(header::SET_COOKIE) {
        if let Ok(raw) = cookie.to_str()
            && let Ok(value) = HeaderValue::from_str(&isolate_cookie(raw, &cookie_target))
        {
            response.headers_mut().append(header::SET_COOKIE, value);
        }
    }
    apply_frame_headers(response.headers_mut(), &ancestors, false);
    Ok(response)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grant() -> PreviewGrant {
        PreviewGrant {
            preview_id: "test".into(),
            generation: "run1".into(),
            origin: Url::parse("http://p-test.localhost:8080/").unwrap(),
            workbench_origin: "http://localhost:8080".into(),
            expires_at: i64::MAX,
            browser_only: false,
        }
    }

    #[test]
    fn access_uses_backend_authority_behind_vite_and_preserves_forwarded_ports() {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static("127.0.0.1:3210"));
        assert_eq!(
            backend_origin_for_access("http://localhost:5173", &headers).unwrap(),
            "http://127.0.0.1:3210"
        );
        headers.insert(header::HOST, HeaderValue::from_static("localhost:43210"));
        assert_eq!(
            backend_origin_for_access("http://localhost:43210", &headers).unwrap(),
            "http://localhost:43210"
        );
        headers.insert(header::HOST, HeaderValue::from_static("agena.example.com"));
        headers.insert("x-forwarded-proto", HeaderValue::from_static("https"));
        assert_eq!(
            backend_origin_for_access("https://agena.example.com", &headers).unwrap(),
            "https://agena.example.com"
        );
    }

    #[test]
    fn application_credentials_are_preserved_on_isolated_origin() {
        let mut source = HeaderMap::new();
        source.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer app-token"),
        );
        source.insert(header::COOKIE, HeaderValue::from_static("session=app"));
        source.insert(
            header::ORIGIN,
            HeaderValue::from_static("http://p-test.localhost:8080"),
        );
        source.insert(
            header::CONNECTION,
            HeaderValue::from_static("keep-alive, x-private-hop"),
        );
        source.insert("x-private-hop", HeaderValue::from_static("drop"));
        let result = request_headers(
            &source,
            &Url::parse("http://127.0.0.1:5173/").unwrap(),
            &grant(),
            false,
        );
        assert_eq!(result[header::AUTHORIZATION], "Bearer app-token");
        assert_eq!(result[header::COOKIE], "session=app");
        assert_eq!(result[header::ORIGIN], "http://127.0.0.1:5173");
        assert!(!result.contains_key("x-private-hop"));
    }

    #[test]
    fn frame_policy_preserves_upstream_restrictions_and_isolates_cookies() {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::CONTENT_SECURITY_POLICY,
            HeaderValue::from_static(
                "default-src 'self'; object-src 'none'; frame-ancestors 'none'",
            ),
        );
        headers.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
        apply_frame_headers(&mut headers, "'self' https://ui.example.com", false);
        let policies = headers
            .get_all(header::CONTENT_SECURITY_POLICY)
            .iter()
            .map(|v| v.to_str().unwrap())
            .collect::<Vec<_>>()
            .join("; ");
        assert!(policies.contains("default-src 'self'"));
        assert!(policies.contains("object-src 'none'"));
        assert!(policies.contains("frame-ancestors 'self' https://ui.example.com"));
        assert!(!policies.contains("frame-ancestors 'none'"));
        assert!(!headers.contains_key(header::X_FRAME_OPTIONS));
        assert_eq!(
            isolate_cookie(
                "sid=abc; Domain=127.0.0.1; Path=/; HttpOnly; SameSite=Lax",
                &Url::parse("http://127.0.0.1:5173/").unwrap(),
            ),
            "sid=abc; Path=/; HttpOnly; SameSite=Lax"
        );
    }

    #[test]
    fn cookie_names_and_upstream_mount_paths_survive_proxying() {
        let target = Url::parse("http://127.0.0.1:5173/app/").unwrap();
        for (input, expected) in [
            (
                "domain=app-value; Domain=localhost; Path=/app; HttpOnly",
                "domain=app-value; Path=/; HttpOnly",
            ),
            (
                "path=value; Path=/app/account; SameSite=Lax",
                "path=value; Path=/account; SameSite=Lax",
            ),
            ("sid=value; Path=/app/", "sid=value; Path=/"),
            (
                "sid=value; Path=/application",
                "sid=value; Path=/application",
            ),
        ] {
            assert_eq!(isolate_cookie(input, &target), expected);
        }
        let target = Url::parse("http://127.0.0.1:5173/app/admin/").unwrap();
        assert_eq!(
            isolate_cookie("sid=value; Path=/app", &target),
            "sid=value; Path=/"
        );
    }

    #[tokio::test]
    async fn revoked_http_requests_do_not_keep_waiting_for_upstream_headers() {
        let (revoke, revoked) = tokio::sync::oneshot::channel::<()>();
        revoke.send(()).unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            guard_http_response(std::future::pending(), async {
                let _ = revoked.await;
            }),
        )
        .await
        .expect("revocation must interrupt response-header waiting");
        assert!(result.is_err());
    }

    #[tokio::test]
    async fn proxy_upload_timeout_tracks_progress_then_bounds_response_header_waiting() {
        async fn upstream(request: Request<Body>) -> Response {
            let path = request.uri().path().to_owned();
            let bytes = axum::body::to_bytes(request.into_body(), 4096)
                .await
                .unwrap();
            if path == "/headers" {
                return std::future::pending().await;
            }
            Response::new(Body::from(bytes))
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, axum::Router::new().fallback(upstream))
                .await
                .unwrap();
        });
        let chunks = futures_util::stream::unfold(0, |chunk| async move {
            if chunk == 8 {
                None
            } else {
                tokio::time::sleep(Duration::from_millis(40)).await;
                Some((
                    Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"data")),
                    chunk + 1,
                ))
            }
        });
        // The upload takes over 320 ms in total but never goes idle for 150 ms.
        let response = send_proxy_request_with_idle_timeout(
            client().unwrap().post(target.clone()),
            Body::from_stream(chunks),
            Duration::from_millis(150),
        )
        .await
        .expect("a progressing upload must not hit a total response timeout");
        assert_eq!(response.bytes().await.unwrap().len(), 32);
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            send_proxy_request_with_idle_timeout(
                client().unwrap().post(target.join("headers").unwrap()),
                Body::from("complete request"),
                Duration::from_millis(100),
            ),
        )
        .await
        .expect("response headers still have a deadline after upload completion");
        assert!(result.is_err());
        server.abort();
    }

    #[test]
    fn control_proxy_document_policy_uses_opaque_sandbox() {
        let mut headers = HeaderMap::new();
        apply_frame_headers(&mut headers, "'self'", true);
        let policy = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert!(policy.contains("sandbox allow-scripts"));
        assert!(!policy.contains("allow-same-origin"));
    }

    #[test]
    fn redirects_resolve_against_request_and_strip_upstream_prefix_once() {
        let preview = grant().origin;
        let target = Url::parse("http://127.0.0.1:5173/").unwrap();
        let request = target.join("account/login").unwrap();
        assert_eq!(
            rewrite_location("verify?step=2#code", &request, &target, &preview).unwrap(),
            "http://p-test.localhost:8080/account/verify?step=2#code"
        );
        assert_eq!(
            rewrite_location("/dashboard", &request, &target, &preview).unwrap(),
            "http://p-test.localhost:8080/dashboard"
        );
        for location in [
            "http://localhost:5173/dashboard",
            "http://[::1]:5173/dashboard",
        ] {
            assert_eq!(
                rewrite_location(location, &request, &target, &preview).unwrap(),
                "http://p-test.localhost:8080/dashboard"
            );
        }
        for location in [
            "https://localhost:5173/dashboard",
            "http://localhost:5174/dashboard",
            "http://app.localhost:5173/dashboard",
            "http://127.0.0.2:5173/dashboard",
            "http://external.example:5173/dashboard",
        ] {
            assert!(
                rewrite_location(location, &request, &target, &preview).is_none(),
                "{location}"
            );
        }
        let target = Url::parse("http://127.0.0.1:5173/app/").unwrap();
        let request = target.join("account/login").unwrap();
        assert_eq!(
            rewrite_location("verify", &request, &target, &preview).unwrap(),
            "http://p-test.localhost:8080/account/verify"
        );
        assert_eq!(
            rewrite_location("/app/home", &request, &target, &preview).unwrap(),
            "http://p-test.localhost:8080/home"
        );
        assert_eq!(
            rewrite_location("/app", &request, &target, &preview).unwrap(),
            "http://p-test.localhost:8080/"
        );
        assert!(
            rewrite_location("https://login.example.com/", &request, &target, &preview).is_none()
        );
        assert!(rewrite_location("/another-app/", &request, &target, &preview).is_none());
    }

    #[test]
    fn browser_policy_restricts_connections_children_and_popups_only_for_agents() {
        let mut headers = HeaderMap::new();
        let mut grant = grant();
        apply_browser_policy(&mut headers, &grant);
        assert!(!headers.contains_key(header::CONTENT_SECURITY_POLICY));
        grant.browser_only = true;
        apply_browser_policy(&mut headers, &grant);
        let policy = headers[header::CONTENT_SECURITY_POLICY].to_str().unwrap();
        assert!(policy.contains("connect-src 'self' ws://p-test.localhost:8080"));
        assert!(policy.contains("frame-src 'self'"));
        assert!(policy.contains("worker-src 'self' blob:"));
        assert!(
            policy.contains("sandbox allow-scripts allow-forms allow-same-origin allow-downloads")
        );
        assert!(!policy.contains("allow-popups"));
    }

    #[tokio::test]
    async fn real_http_proxy_preserves_app_credentials_paths_redirects_and_streaming() {
        use futures_util::StreamExt;
        async fn upstream(request: Request<Body>) -> Response {
            if request.uri().path() == "/account/login" {
                return Response::builder()
                    .status(302)
                    .header(header::LOCATION, "verify?step=2")
                    .body(Body::empty())
                    .unwrap();
            }
            if request.uri().path() == "/events" {
                let events = futures_util::stream::once(async {
                    Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"data: ready\n\n"))
                })
                .chain(futures_util::stream::pending());
                return Response::builder()
                    .header(header::CONTENT_TYPE, "text/event-stream")
                    .body(Body::from_stream(events))
                    .unwrap();
            }
            let (parts, body) = request.into_parts();
            let body = axum::body::to_bytes(body, 1024).await.unwrap();
            let observed = serde_json::json!({
                "path": parts.uri.path(), "query": parts.uri.query(), "method": parts.method.as_str(),
                "authorization": parts.headers.get(header::AUTHORIZATION).and_then(|v| v.to_str().ok()),
                "cookie": parts.headers.get(header::COOKIE).and_then(|v| v.to_str().ok()),
                "origin": parts.headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()),
                "body": String::from_utf8_lossy(&body),
            });
            Response::builder()
                .header(header::CONTENT_TYPE, "application/json")
                .header(
                    header::SET_COOKIE,
                    "sid=app; Domain=localhost; Path=/; HttpOnly",
                )
                .header(
                    header::CONTENT_SECURITY_POLICY,
                    "object-src 'none'; frame-ancestors 'none'",
                )
                .body(Body::from(observed.to_string()))
                .unwrap()
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, axum::Router::new().fallback(upstream))
                .await
                .unwrap();
        });
        let grant = grant();
        let response = proxy_http(
            Request::builder()
                .method(Method::POST)
                .uri("/api/items?filter=a%20b")
                .header(header::AUTHORIZATION, "Bearer app-only")
                .header(header::COOKIE, "sid=app")
                .header(header::ORIGIN, grant.origin.origin().ascii_serialization())
                .body(Body::from("item=hello world"))
                .unwrap(),
            &target,
            &grant,
        )
        .await
        .unwrap();
        assert_eq!(
            response.headers()[header::SET_COOKIE],
            "sid=app; Path=/; HttpOnly"
        );
        assert!(
            response
                .headers()
                .get_all(header::CONTENT_SECURITY_POLICY)
                .iter()
                .any(|value| value.to_str().unwrap().contains("object-src 'none'"))
        );
        let observed: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(response.into_body(), 4096)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(observed["path"], "/api/items");
        assert_eq!(observed["query"], "filter=a%20b");
        assert_eq!(observed["authorization"], "Bearer app-only");
        assert_eq!(observed["cookie"], "sid=app");
        assert_eq!(observed["origin"], target.origin().ascii_serialization());
        assert_eq!(observed["body"], "item=hello world");
        let redirect = proxy_http(
            Request::builder()
                .uri("/account/login")
                .body(Body::empty())
                .unwrap(),
            &target,
            &grant,
        )
        .await
        .unwrap();
        assert_eq!(redirect.status(), StatusCode::FOUND);
        assert_eq!(
            redirect.headers()[header::LOCATION],
            "http://p-test.localhost:8080/account/verify?step=2"
        );
        let (revoke, revoked) = tokio::sync::oneshot::channel::<()>();
        let events = guard_http_response(
            proxy_http(
                Request::builder()
                    .uri("/events")
                    .body(Body::empty())
                    .unwrap(),
                &target,
                &grant,
            ),
            async {
                let _ = revoked.await;
            },
        )
        .await
        .unwrap();
        let mut stream = events.into_body().into_data_stream();
        let first = tokio::time::timeout(Duration::from_secs(2), stream.next())
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        assert_eq!(&first[..], b"data: ready\n\n");
        revoke.send(()).unwrap();
        assert!(
            tokio::time::timeout(Duration::from_secs(1), stream.next())
                .await
                .expect("revocation must terminate an already-streaming response")
                .is_none()
        );
        server.abort();
    }

    #[test]
    fn extract_preview_path_token_parses_capability_prefix() {
        assert_eq!(
            extract_preview_path_token("/_preview/abc123"),
            Some("abc123")
        );
        assert_eq!(
            extract_preview_path_token("/_preview/abc123/"),
            Some("abc123")
        );
        assert_eq!(
            extract_preview_path_token("/_preview/abc123/assets/app.js"),
            Some("abc123")
        );
        assert_eq!(extract_preview_path_token("/_preview/"), None);
        assert_eq!(extract_preview_path_token("/_preview"), None);
        assert_eq!(extract_preview_path_token("/api/v1/health"), None);
    }

    #[tokio::test]
    async fn proxy_path_http_rewrites_urls_strips_cookies_and_applies_sandbox_headers() {
        async fn upstream(request: Request<Body>) -> Response {
            match request.uri().path() {
                "/" => Response::builder()
                    .header(header::CONTENT_TYPE, "text/html; charset=utf-8")
                    .header(header::SET_COOKIE, "sid=secret; HttpOnly")
                    .header(header::X_FRAME_OPTIONS, "DENY")
                    .body(Body::from(
                        "<html><head><link href=\"/style.css\"></head><body><script src=\"/app.js\"></script></body></html>",
                    ))
                    .unwrap(),
                "/style.css" => Response::builder()
                    .header(header::CONTENT_TYPE, "text/css")
                    .header(header::SET_COOKIE, "css=1")
                    .body(Body::from("body { background: url(/bg.png); }"))
                    .unwrap(),
                "/redirect" => Response::builder()
                    .status(StatusCode::FOUND)
                    .header(header::LOCATION, "/dashboard")
                    .body(Body::empty())
                    .unwrap(),
                "/echo" => {
                    let has_auth = request.headers().contains_key(header::AUTHORIZATION);
                    let cookie = request
                        .headers()
                        .get(header::COOKIE)
                        .and_then(|v| v.to_str().ok());
                    Response::builder()
                        .header(header::CONTENT_TYPE, "application/json")
                        .body(Body::from(
                            serde_json::json!({ "auth": has_auth, "cookie": cookie }).to_string(),
                        ))
                        .unwrap()
                }
                _ => StatusCode::NOT_FOUND.into_response(),
            }
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, axum::Router::new().fallback(upstream))
                .await
                .unwrap();
        });
        let lease = PreviewPathLease {
            token: "tok_abc".to_owned(),
            target: PreviewLeaseTarget::ProxyUpstream {
                preview_id: "demo".to_owned(),
                generation: "gen1".to_owned(),
                cookies: Arc::new(super::super::static_lease::PreviewCookieJar::new()),
            },
            workbench_origin: "https://agena.example.com".to_owned(),
            expires_at: i64::MAX,
        };

        // HTML document
        let resp = proxy_path_http(
            Request::builder()
                .uri("/_preview/tok_abc/")
                .body(Body::empty())
                .unwrap(),
            &target,
            &lease,
        )
        .await
        .unwrap();
        assert!(!resp.headers().contains_key(header::SET_COOKIE));
        assert!(!resp.headers().contains_key(header::X_FRAME_OPTIONS));
        let csp = resp.headers()[header::CONTENT_SECURITY_POLICY]
            .to_str()
            .unwrap();
        assert!(csp.contains("frame-ancestors 'self' https://agena.example.com"));
        assert!(csp.contains(
            "sandbox allow-scripts allow-forms allow-downloads allow-popups allow-modals"
        ));
        assert!(!csp.contains("allow-same-origin"));
        let html = String::from_utf8(
            axum::body::to_bytes(resp.into_body(), 65536)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(html.contains("href=\"/_preview/tok_abc/style.css\""));
        assert!(html.contains("src=\"/_preview/tok_abc/app.js\""));
        assert!(html.contains("localStorage"));

        // CSS subresource
        let resp = proxy_path_http(
            Request::builder()
                .uri("/_preview/tok_abc/style.css")
                .body(Body::empty())
                .unwrap(),
            &target,
            &lease,
        )
        .await
        .unwrap();
        assert!(!resp.headers().contains_key(header::SET_COOKIE));
        assert_eq!(resp.headers()[header::ACCESS_CONTROL_ALLOW_ORIGIN], "*");
        assert_eq!(
            resp.headers()["cross-origin-resource-policy"],
            "cross-origin"
        );
        let css = String::from_utf8(
            axum::body::to_bytes(resp.into_body(), 4096)
                .await
                .unwrap()
                .to_vec(),
        )
        .unwrap();
        assert!(css.contains("url(/_preview/tok_abc/bg.png)"));

        // Redirect Location rewrite
        let resp = proxy_path_http(
            Request::builder()
                .uri("/_preview/tok_abc/redirect")
                .body(Body::empty())
                .unwrap(),
            &target,
            &lease,
        )
        .await
        .unwrap();
        assert_eq!(resp.status(), StatusCode::FOUND);
        assert_eq!(
            resp.headers()[header::LOCATION],
            "/_preview/tok_abc/dashboard"
        );

        // Workbench credentials never reach upstream; isolated per-lease cookie jar replays only upstream's own cookies.
        let resp = proxy_path_http(
            Request::builder()
                .uri("/_preview/tok_abc/echo")
                .header(header::AUTHORIZATION, "Bearer secret")
                .header(header::COOKIE, "workbench=secret")
                .body(Body::empty())
                .unwrap(),
            &target,
            &lease,
        )
        .await
        .unwrap();
        let body: serde_json::Value =
            serde_json::from_slice(&axum::body::to_bytes(resp.into_body(), 4096).await.unwrap())
                .unwrap();
        assert_eq!(body["auth"], false);
        assert_eq!(body["cookie"], "css=1; sid=secret");

        let fresh_lease = PreviewPathLease {
            token: "tok_fresh".to_owned(),
            target: PreviewLeaseTarget::ProxyUpstream {
                preview_id: "demo".to_owned(),
                generation: "gen1".to_owned(),
                cookies: Arc::new(super::super::static_lease::PreviewCookieJar::new()),
            },
            workbench_origin: "https://agena.example.com".to_owned(),
            expires_at: i64::MAX,
        };
        let fresh_resp = proxy_path_http(
            Request::builder()
                .uri("/_preview/tok_fresh/echo")
                .header(header::AUTHORIZATION, "Bearer secret")
                .header(header::COOKIE, "workbench=secret")
                .body(Body::empty())
                .unwrap(),
            &target,
            &fresh_lease,
        )
        .await
        .unwrap();
        let fresh_body: serde_json::Value = serde_json::from_slice(
            &axum::body::to_bytes(fresh_resp.into_body(), 4096)
                .await
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            fresh_body,
            serde_json::json!({ "auth": false, "cookie": null })
        );

        server.abort();
    }
}
