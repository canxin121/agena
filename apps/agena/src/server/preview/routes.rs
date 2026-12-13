use std::sync::{Arc, OnceLock};
use std::time::Duration;

use axum::Json;
use axum::body::Body;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{FromRequestParts, OriginalUri, Path, Query, State};
use axum::http::{HeaderMap, HeaderName, HeaderValue, Request, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use futures_util::{SinkExt, StreamExt};
use regex::Regex;
use serde::{Deserialize, Serialize};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::protocol::{
    CloseFrame as TungsteniteCloseFrame, Message as TungsteniteMessage,
};
use url::{Host, Url};

use crate::server::preview::registry::{
    PreviewSessionCreateRequest, PreviewSessionRecord, PreviewSessionUpdatePatch,
    PreviewSessionsResponse, build_proxy_target_url, validate_preview_target_url,
    websocket_target_url,
};
use crate::{ApiResult, AppError, AppState};

const PREVIEW_DISCOVERY_HOSTS: [&str; 3] = ["127.0.0.1", "[::1]", "localhost"];
const PREVIEW_DISCOVERY_PORTS: [u16; 8] = [5173, 3000, 4173, 8080, 8000, 4200, 4321, 5174];
const PREVIEW_PROXY_BASE_PREFIX: &str = "/api/v1/workbench/preview/s/";

#[derive(Debug, Deserialize)]
pub(crate) struct WorkspacePreviewQuery {
    pub(crate) directory: Option<String>,
    pub(crate) target: Option<String>,
}

#[derive(Debug, Deserialize)]
pub(crate) struct WorkspacePreviewProxyQuery {
    pub(crate) target: String,
    pub(crate) refresh: Option<String>,
}

#[derive(Debug, Serialize)]
pub(crate) struct WorkspacePreviewResponse {
    pub(crate) url: String,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkspacePreviewSessionCreateBody {
    pub(crate) id: String,
    pub(crate) directory: String,
    pub(crate) run_directory: String,
    pub(crate) agena_session_id: Option<String>,
    pub(crate) command: String,
    pub(crate) args: Vec<String>,
    pub(crate) logs_path: String,
    pub(crate) target_url: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkspacePreviewSessionDiscoverBody {
    pub(crate) id: String,
    pub(crate) directory: String,
    pub(crate) run_directory: String,
    pub(crate) agena_session_id: Option<String>,
    pub(crate) command: String,
    pub(crate) args: Vec<String>,
    pub(crate) logs_path: String,
}

#[derive(Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkspacePreviewSessionUpdateBody {
    pub(crate) directory: Option<String>,
    pub(crate) run_directory: Option<String>,
    pub(crate) agena_session_id: Option<String>,
    pub(crate) command: Option<String>,
    pub(crate) args: Option<Vec<String>>,
    pub(crate) logs_path: Option<String>,
    pub(crate) target_url: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkspacePreviewSessionDeleteResponse {
    pub(crate) ok: bool,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct WorkspacePreviewSessionRenameBody {
    pub(crate) id: String,
}

pub(crate) async fn workspace_preview_get(
    Query(query): Query<WorkspacePreviewQuery>,
) -> ApiResult<Json<WorkspacePreviewResponse>> {
    if let Some(raw_target) = query.target.as_deref() {
        let target = validate_preview_target_url(raw_target)?;
        return Ok(Json(WorkspacePreviewResponse {
            url: target.to_string(),
        }));
    }

    let _ = query.directory;
    if let Some(target) = discover_preview_target().await? {
        return Ok(Json(WorkspacePreviewResponse {
            url: target.to_string(),
        }));
    }

    Err(AppError::not_found(
        "No reachable local preview target found",
    ))
}

pub(crate) async fn workspace_preview_url_get(
    query: Query<WorkspacePreviewQuery>,
) -> ApiResult<Json<WorkspacePreviewResponse>> {
    workspace_preview_get(query).await
}

pub(crate) async fn workspace_preview_proxy_get(
    State(state): State<Arc<AppState>>,
    Query(query): Query<WorkspacePreviewProxyQuery>,
) -> ApiResult<Response> {
    let _ = query.refresh;
    let target = validate_preview_target_url(&query.target)?;
    state.workspace_preview_access.validate_upstream(&target)?;
    let client = preview_proxy_client()?;

    let upstream = match tokio::time::timeout(
        Duration::from_secs(15),
        client.get(target.clone()).send(),
    )
    .await
    {
        Ok(Ok(resp)) => resp,
        Ok(Err(err)) if err.is_connect() => {
            let mut connected = None;
            for alt in super::gateway::alternate_loopback_targets(&target) {
                if let Ok(Ok(resp)) =
                    tokio::time::timeout(Duration::from_secs(15), client.get(alt).send()).await
                {
                    connected = Some(resp);
                    break;
                }
            }
            match connected {
                Some(resp) => resp,
                None => {
                    return Err(AppError::bad_gateway(format!(
                        "failed to fetch preview target {target}: {err}"
                    )));
                }
            }
        }
        Ok(Err(err)) => {
            return Err(AppError::bad_gateway(format!(
                "failed to fetch preview target {target}: {err}"
            )));
        }
        Err(_) => return Err(AppError::bad_gateway("preview upstream response timed out")),
    };

    response_from_upstream(upstream).await
}

pub(crate) async fn workspace_preview_sessions_get(
    State(state): State<std::sync::Arc<AppState>>,
    headers: HeaderMap,
) -> ApiResult<Response> {
    let etag = format!("W/\"{}\"", state.workspace_preview_registry.revision());
    let unchanged = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|h| h.to_str().ok())
        == Some(etag.as_str());
    let mut response = if unchanged {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        Json(state.workspace_preview_registry.list_all().await?).into_response()
    };
    response.headers_mut().insert(
        header::ETAG,
        HeaderValue::from_str(&etag).expect("preview revision tag"),
    );
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    Ok(response)
}

pub(crate) async fn workspace_preview_sessions_events(
    State(state): State<Arc<AppState>>,
) -> Response {
    use axum::response::sse::{Event, KeepAlive, Sse};
    let registry = state.workspace_preview_registry.clone();
    let mut changes = registry.subscribe();
    let stream = async_stream::stream! {
        let mut previous: Option<String> = None;
        let mut failures = 0_u32;
        loop {
            let (revision, payload) = match registry.event_payload(previous.as_deref()).await {
                Ok(frame) => { failures = 0; frame }
                Err(error) => {
                    tracing::warn!(target: "agena.preview_registry", error = %error, "Failed to prepare preview event");
                    failures = (failures + 1).min(5);
                    tokio::time::sleep(Duration::from_secs((5_u64 << (failures - 1)).min(60))).await;
                    continue;
                }
            };
            if let Some(payload) = payload {
                yield Ok::<_, std::convert::Infallible>(Event::default().data(payload.as_ref()));
            }
            previous = Some(revision);
            if changes.changed().await.is_err() { break; }
        }
    };
    Sse::new(stream)
        .keep_alive(KeepAlive::new().interval(Duration::from_secs(25)))
        .into_response()
}

pub(crate) async fn workspace_preview_sessions_by_id_get(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<PreviewSessionRecord>> {
    let trimmed = id.trim();
    if trimmed.is_empty() {
        return Err(AppError::bad_request("id is required"));
    }

    let session = state
        .workspace_preview_registry
        .get_by_id(trimmed)
        .await
        .ok_or_else(|| AppError::not_found(format!("preview session not found: {trimmed}")))?;
    Ok(Json(session))
}

pub(crate) async fn workspace_preview_sessions_post(
    State(state): State<Arc<AppState>>,
    Json(body): Json<WorkspacePreviewSessionCreateBody>,
) -> ApiResult<Json<PreviewSessionRecord>> {
    let session = create_server_preview_session(&state, body).await?;
    Ok(Json(session))
}

pub(crate) async fn workspace_preview_sessions_discover_post(
    State(state): State<Arc<AppState>>,
    Json(body): Json<WorkspacePreviewSessionDiscoverBody>,
) -> ApiResult<Json<PreviewSessionRecord>> {
    let Some(target) = discover_preview_target().await? else {
        return Err(AppError::not_found(
            "No reachable local preview target found",
        ));
    };
    let WorkspacePreviewSessionDiscoverBody {
        id,
        directory,
        run_directory,
        agena_session_id,
        command,
        args,
        logs_path,
    } = body;
    let session = state
        .workspace_preview_registry
        .create_server_session(PreviewSessionCreateRequest {
            id,
            directory,
            run_directory,
            agena_session_id,
            command,
            args,
            logs_path,
            target_url: target,
        })
        .await?;
    Ok(Json(session))
}

pub(crate) async fn workspace_preview_sessions_delete(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<WorkspacePreviewSessionDeleteResponse>> {
    state.workspace_preview_access.revoke(&id).await;
    state.workspace_preview_runtime.delete_by_id(&id).await?;
    Ok(Json(WorkspacePreviewSessionDeleteResponse { ok: true }))
}

pub(crate) async fn workspace_preview_sessions_put(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<WorkspacePreviewSessionUpdateBody>,
) -> ApiResult<Json<PreviewSessionRecord>> {
    let previous_hosts = state
        .workspace_preview_access
        .hosts_for_preview(id.trim())
        .await;
    let updated = state
        .workspace_preview_runtime
        .update_by_id(
            id.trim(),
            PreviewSessionUpdatePatch {
                directory: body.directory,
                run_directory: body.run_directory,
                agena_session_id: body.agena_session_id,
                command: body.command,
                args: body.args,
                logs_path: body.logs_path,
                target_url: body.target_url,
            },
        )
        .await?;
    state
        .workspace_preview_access
        .revoke_hosts(&previous_hosts)
        .await;
    state
        .workspace_preview_access
        .revoke_path_leases(id.trim())
        .await;
    Ok(Json(updated))
}

pub(crate) async fn workspace_preview_sessions_rename_post(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    Json(body): Json<WorkspacePreviewSessionRenameBody>,
) -> ApiResult<Json<PreviewSessionRecord>> {
    let previous_hosts = state
        .workspace_preview_access
        .hosts_for_preview(id.trim())
        .await;
    let updated = state
        .workspace_preview_runtime
        .rename_by_id(id.trim(), body.id.trim())
        .await?;
    state
        .workspace_preview_access
        .revoke_hosts(&previous_hosts)
        .await;
    state
        .workspace_preview_access
        .revoke_path_leases(id.trim())
        .await;
    Ok(Json(updated))
}

pub(crate) async fn workspace_preview_sessions_start_post(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<PreviewSessionRecord>> {
    let previous_hosts = state
        .workspace_preview_access
        .hosts_for_preview(id.trim())
        .await;
    let updated = state.workspace_preview_runtime.start_by_id(&id).await?;
    let generation = super::access::run_generation(&updated);
    state
        .workspace_preview_access
        .revoke_hosts_except_generation(&previous_hosts, &generation)
        .await;
    state
        .workspace_preview_access
        .revoke_path_leases_except_generation(id.trim(), &generation)
        .await;
    Ok(Json(updated))
}

pub(crate) async fn workspace_preview_sessions_stop_post(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> ApiResult<Json<PreviewSessionRecord>> {
    state.workspace_preview_access.revoke(&id).await;
    let updated = state.workspace_preview_runtime.stop_by_id(&id).await?;
    Ok(Json(updated))
}

pub(crate) async fn workspace_preview_session_proxy_root(
    state: State<std::sync::Arc<AppState>>,
    Path(id): Path<String>,
    request: Request<Body>,
) -> ApiResult<Response> {
    proxy_preview_session(state, id, request).await
}

pub(crate) async fn workspace_preview_session_proxy_path(
    state: State<std::sync::Arc<AppState>>,
    Path((id, _path)): Path<(String, String)>,
    request: Request<Body>,
) -> ApiResult<Response> {
    proxy_preview_session(state, id, request).await
}

async fn proxy_preview_session(
    State(state): State<std::sync::Arc<AppState>>,
    id: String,
    request: Request<Body>,
) -> ApiResult<Response> {
    let record = state
        .workspace_preview_registry
        .get_by_id(&id)
        .await
        .ok_or_else(|| AppError::not_found(format!("preview session not found: {id}")))?;
    let proxy_base_path = record.proxy_base_path.clone();
    let target = state.workspace_preview_access.validate_record(&record)?;
    if !state.workspace_preview_runtime.can_proxy_record(&record) {
        return Err(AppError::conflict(
            "preview process stopped or changed; restart the preview",
        ));
    }

    let (parts, body) = request.into_parts();
    let original_uri = parts
        .extensions
        .get::<OriginalUri>()
        .map(|uri| uri.0.clone())
        .unwrap_or_else(|| parts.uri.clone());
    // Axum's Path extractor decodes escapes. Proxy paths must preserve the
    // original representation: a%2Fb and a/b can name different app routes.
    let path = original_uri
        .path()
        .strip_prefix(&proxy_base_path)
        .map(str::to_owned);
    let changed = wait_for_preview_change(state.clone(), record.clone());

    if is_websocket_upgrade_request(&parts.headers, &parts.method) {
        return super::gateway::guard_http_response(
            proxy_preview_session_websocket(state, parts, path, target, original_uri, record),
            changed,
        )
        .await;
    }

    super::gateway::guard_http_response(
        proxy_preview_session_http(parts, body, path, target, original_uri, &proxy_base_path),
        changed,
    )
    .await
}

async fn wait_for_preview_change(state: Arc<AppState>, original: PreviewSessionRecord) {
    let generation = super::access::run_generation(&original);
    loop {
        let record = state
            .workspace_preview_registry
            .get_by_id(&original.id)
            .await;
        if record.is_none_or(|record| {
            super::access::run_generation(&record) != generation
                || !state.workspace_preview_runtime.can_proxy_record(&record)
        }) {
            return;
        }
        tokio::time::sleep(Duration::from_secs(1)).await;
    }
}

async fn proxy_preview_session_http(
    parts: axum::http::request::Parts,
    body: Body,
    path: Option<String>,
    mut target: Url,
    original_uri: Uri,
    proxy_base_path: &str,
) -> ApiResult<Response> {
    let client = preview_proxy_client()?;
    let filtered_headers = filtered_request_headers(&parts.headers);
    let content_len = parts
        .headers
        .get(header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .unwrap_or(0);
    let has_chunked_te = parts.headers.contains_key(header::TRANSFER_ENCODING);
    let is_bodyless_method = matches!(
        parts.method,
        axum::http::Method::GET
            | axum::http::Method::HEAD
            | axum::http::Method::OPTIONS
            | axum::http::Method::DELETE
    ) && content_len == 0
        && !has_chunked_te;
    let fallback_targets = super::gateway::alternate_loopback_targets(&target);
    let can_buffer_for_loopback_retry = !fallback_targets.is_empty()
        && !has_chunked_te
        && content_len <= super::gateway::MAX_LOOPBACK_RETRY_BODY_BYTES as u64;

    let upstream = if is_bodyless_method || can_buffer_for_loopback_retry {
        let buffered_body = if is_bodyless_method {
            axum::body::Bytes::new()
        } else {
            tokio::time::timeout(
                Duration::from_secs(15),
                axum::body::to_bytes(body, super::gateway::MAX_LOOPBACK_RETRY_BODY_BYTES),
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
                build_proxy_target_url(attempt_target, path.as_deref(), original_uri.query());
            let mut req = client
                .request(parts.method.clone(), attempt_url)
                .headers(filtered_headers.clone());
            if !is_bodyless_method {
                req = req
                    .header(header::CONTENT_LENGTH, payload.len())
                    .body(payload);
            }
            req.send()
        };
        match tokio::time::timeout(
            Duration::from_secs(15),
            send_attempt(&target, buffered_body.clone()),
        )
        .await
        {
            Ok(Ok(resp)) => resp,
            Ok(Err(err)) if err.is_connect() && !fallback_targets.is_empty() => {
                let mut connected = None;
                for alt in fallback_targets {
                    if let Ok(Ok(resp)) = tokio::time::timeout(
                        Duration::from_secs(15),
                        send_attempt(&alt, buffered_body.clone()),
                    )
                    .await
                    {
                        target = alt;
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
        let upstream_url = build_proxy_target_url(&target, path.as_deref(), original_uri.query());
        let mut request = client
            .request(parts.method, upstream_url)
            .headers(filtered_headers);
        // The body is forwarded byte-for-byte. Preserve its known length so
        // servers without chunked-request support (including Python's stdlib)
        // receive JSON/form bodies correctly. Hop-by-hop framing stays filtered.
        if let Some(length) = parts.headers.get(header::CONTENT_LENGTH)
            && !super::gateway::hop_header(&header::CONTENT_LENGTH, &parts.headers)
        {
            request = request.header(header::CONTENT_LENGTH, length);
        }
        super::gateway::send_proxy_request(request, body).await?
    };

    response_from_upstream_for_session(upstream, proxy_base_path, &target).await
}

fn normalize_proxy_base_path(input: &str) -> String {
    let trimmed = input.trim();
    if trimmed.is_empty() || !trimmed.starts_with('/') {
        return String::new();
    }
    if trimmed.ends_with('/') {
        trimmed.to_string()
    } else {
        format!("{trimmed}/")
    }
}

fn should_rewrite_root_absolute(value: &str, proxy_base_path: &str) -> bool {
    if value.starts_with(proxy_base_path) {
        return false;
    }
    if value.starts_with(PREVIEW_PROXY_BASE_PREFIX) || value.starts_with("/_preview/") {
        return false;
    }
    true
}

fn map_target_path_to_proxy(path: &str, base: &str, target: Option<&Url>) -> String {
    if let Some(target) = target {
        let target_base = target.path().trim_end_matches('/');
        if !target_base.is_empty() {
            if path == target_base {
                return base.to_owned();
            }
            let prefix = format!("{target_base}/");
            if let Some(rest) = path.strip_prefix(&prefix) {
                return format!("{base}{}", rest.trim_start_matches('/'));
            }
        }
    }
    format!("{base}{}", path.trim_start_matches('/'))
}

fn rewrite_url_value_for_target(raw: &str, base: &str, target: Option<&Url>) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('#')
        || trimmed.starts_with(base)
        || trimmed.starts_with(PREVIEW_PROXY_BASE_PREFIX)
        || trimmed.starts_with("/_preview/")
    {
        return None;
    }

    if trimmed.starts_with('/') && !trimmed.starts_with("//") {
        if !should_rewrite_root_absolute(trimmed, base) {
            return None;
        }
        let split_at = trimmed.find(['?', '#']).unwrap_or(trimmed.len());
        let (path_part, suffix) = trimmed.split_at(split_at);
        return Some(format!(
            "{}{suffix}",
            map_target_path_to_proxy(path_part, base, target)
        ));
    }

    let target = target?;
    let candidate = if trimmed.starts_with("//") {
        format!("{}:{trimmed}", target.scheme())
    } else if trimmed
        .get(..7)
        .is_some_and(|p| p.eq_ignore_ascii_case("http://"))
        || trimmed
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
    {
        trimmed.to_owned()
    } else {
        return None;
    };

    let parsed = Url::parse(&candidate).ok()?;
    if parsed.origin() != target.origin() && !is_same_loopback_origin(&parsed, target) {
        return None;
    }

    let mut rewritten = map_target_path_to_proxy(parsed.path(), base, Some(target));
    if let Some(query) = parsed.query() {
        rewritten.push('?');
        rewritten.push_str(query);
    }
    if let Some(fragment) = parsed.fragment() {
        rewritten.push('#');
        rewritten.push_str(fragment);
    }
    Some(rewritten)
}

fn rewrite_srcset_value(raw: &str, base: &str, target: Option<&Url>) -> String {
    let bytes = raw.as_bytes();
    let len = bytes.len();
    let mut idx = 0;
    let mut candidates: Vec<String> = Vec::new();
    let mut changed = false;

    while idx < len {
        while idx < len && (bytes[idx].is_ascii_whitespace() || bytes[idx] == b',') {
            idx += 1;
        }
        if idx >= len {
            break;
        }
        let url_start = idx;
        while idx < len && !bytes[idx].is_ascii_whitespace() {
            idx += 1;
        }
        let mut url_token = &raw[url_start..idx];
        let mut descriptor = String::new();
        if url_token.ends_with(',') {
            url_token = url_token.trim_end_matches(',');
        } else {
            let desc_start = idx;
            let mut parens = 0_usize;
            while idx < len {
                let ch = bytes[idx];
                if ch == b'(' {
                    parens += 1;
                } else if ch == b')' {
                    parens = parens.saturating_sub(1);
                } else if ch == b',' && parens == 0 {
                    idx += 1;
                    break;
                }
                idx += 1;
            }
            let raw_desc = raw[desc_start..idx].trim_end_matches(',').trim();
            if !raw_desc.is_empty() {
                descriptor.push(' ');
                descriptor.push_str(raw_desc);
            }
        }
        if url_token.is_empty() {
            continue;
        }
        if let Some(rewritten) = rewrite_url_value_for_target(url_token, base, target) {
            changed = true;
            candidates.push(format!("{rewritten}{descriptor}"));
        } else {
            candidates.push(format!("{url_token}{descriptor}"));
        }
    }

    if changed {
        candidates.join(", ")
    } else {
        raw.to_owned()
    }
}

fn rewrite_importmap_json(raw: &str, base: &str, target: Option<&Url>) -> Option<String> {
    let mut parsed: serde_json::Value = serde_json::from_str(raw.trim()).ok()?;
    let mut changed = false;
    fn rewrite_map(
        map: &mut serde_json::Map<String, serde_json::Value>,
        base: &str,
        target: Option<&Url>,
        changed: &mut bool,
    ) {
        for value in map.values_mut() {
            if let Some(s) = value.as_str()
                && let Some(rewritten) = rewrite_url_value_for_target(s, base, target)
            {
                *value = serde_json::Value::String(rewritten);
                *changed = true;
            }
        }
    }
    let obj = parsed.as_object_mut()?;
    if let Some(imports) = obj.get_mut("imports").and_then(|v| v.as_object_mut()) {
        rewrite_map(imports, base, target, &mut changed);
    }
    if let Some(scopes) = obj.get_mut("scopes").and_then(|v| v.as_object_mut()) {
        let entries: Vec<(String, serde_json::Value)> =
            std::mem::take(scopes).into_iter().collect();
        for (scope_key, mut scope_val) in entries {
            if let Some(scope_map) = scope_val.as_object_mut() {
                rewrite_map(scope_map, base, target, &mut changed);
            }
            let new_key =
                if let Some(rewritten) = rewrite_url_value_for_target(&scope_key, base, target) {
                    changed = true;
                    rewritten
                } else {
                    scope_key
                };
            scopes.insert(new_key, scope_val);
        }
    }
    changed.then(|| parsed.to_string())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScriptBodyKind {
    ExecutableJs,
    ImportMap,
    DataOrSkip,
}

fn classify_script_tag_type(open_tag: &str) -> ScriptBodyKind {
    if open_tag.contains("data-agena-proxy-shim") {
        return ScriptBodyKind::DataOrSkip;
    }
    static TYPE_ATTR: OnceLock<Regex> = OnceLock::new();
    let type_re = TYPE_ATTR.get_or_init(|| {
        Regex::new(r#"(?i)\btype\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>"']+))"#)
            .expect("preview proxy script type attr regex")
    });
    let Some(caps) = type_re.captures(open_tag) else {
        return ScriptBodyKind::ExecutableJs;
    };
    let raw_type = caps
        .get(1)
        .or_else(|| caps.get(2))
        .or_else(|| caps.get(3))
        .map(|m| m.as_str())
        .unwrap_or("");
    let mime = raw_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    match mime.as_str() {
        ""
        | "module"
        | "text/javascript"
        | "application/javascript"
        | "application/x-javascript"
        | "text/ecmascript"
        | "application/ecmascript"
        | "javascript" => ScriptBodyKind::ExecutableJs,
        "importmap" => ScriptBodyKind::ImportMap,
        _ => ScriptBodyKind::DataOrSkip,
    }
}

fn rewrite_html_open_tag(open_tag: &str, base: &str, target: Option<&Url>) -> String {
    static DOUBLE_QUOTED: OnceLock<Regex> = OnceLock::new();
    static SINGLE_QUOTED: OnceLock<Regex> = OnceLock::new();
    static UNQUOTED: OnceLock<Regex> = OnceLock::new();
    static SRCSET_DQ: OnceLock<Regex> = OnceLock::new();
    static SRCSET_SQ: OnceLock<Regex> = OnceLock::new();
    static STYLE_ATTR_DQ: OnceLock<Regex> = OnceLock::new();
    static STYLE_ATTR_SQ: OnceLock<Regex> = OnceLock::new();
    static META_CSP: OnceLock<Regex> = OnceLock::new();
    static CROSSORIGIN_CREDS: OnceLock<Regex> = OnceLock::new();

    let double_quoted = DOUBLE_QUOTED.get_or_init(|| {
        Regex::new(
            r#"(?i)\b(src|href|action|formaction|poster|hx-get|hx-post|hx-put|hx-patch|hx-delete)\s*=\s*"([^"]+)""#,
        )
        .expect("preview proxy html rewrite regex (double-quoted)")
    });
    let single_quoted = SINGLE_QUOTED.get_or_init(|| {
        Regex::new(
            r#"(?i)\b(src|href|action|formaction|poster|hx-get|hx-post|hx-put|hx-patch|hx-delete)\s*=\s*'([^']+)'"#,
        )
        .expect("preview proxy html rewrite regex (single-quoted)")
    });
    let unquoted = UNQUOTED.get_or_init(|| {
        Regex::new(
            r#"(?i)\b(src|href|action|formaction|poster|hx-get|hx-post|hx-put|hx-patch|hx-delete)\s*=\s*([^\s"'=<>`]+)"#,
        )
        .expect("preview proxy html rewrite regex (unquoted)")
    });
    let srcset_dq = SRCSET_DQ.get_or_init(|| {
        Regex::new(r#"(?i)\b(srcset)\s*=\s*"([^"]+)""#)
            .expect("preview proxy html srcset regex (double-quoted)")
    });
    let srcset_sq = SRCSET_SQ.get_or_init(|| {
        Regex::new(r#"(?i)\b(srcset)\s*=\s*'([^']+)'"#)
            .expect("preview proxy html srcset regex (single-quoted)")
    });
    let style_attr_dq = STYLE_ATTR_DQ.get_or_init(|| {
        Regex::new(r#"(?i)\b(style)\s*=\s*"([^"]*url\([^"]*)""#)
            .expect("preview proxy html inline style attr regex (dq)")
    });
    let style_attr_sq = STYLE_ATTR_SQ.get_or_init(|| {
        Regex::new(r#"(?i)\b(style)\s*=\s*'([^']*url\([^']*)'"#)
            .expect("preview proxy html inline style attr regex (sq)")
    });
    let meta_csp = META_CSP.get_or_init(|| {
        Regex::new(r#"(?i)\bhttp-equiv\s*=\s*(?:"content-security-policy"|'content-security-policy'|content-security-policy)"#)
            .expect("preview proxy meta csp regex")
    });
    let crossorigin_creds = CROSSORIGIN_CREDS.get_or_init(|| {
        Regex::new(
            r#"(?i)\bcrossorigin\s*=\s*(?:"use-credentials"|'use-credentials'|use-credentials)"#,
        )
        .expect("preview proxy crossorigin credentials regex")
    });

    let out = double_quoted
        .replace_all(open_tag, |caps: &regex::Captures<'_>| {
            let attr = caps.get(1).map(|m| m.as_str()).unwrap_or("src");
            let value = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            if let Some(rewritten) = rewrite_url_value_for_target(value, base, target) {
                format!("{attr}=\"{rewritten}\"")
            } else {
                caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
            }
        })
        .into_owned();

    let out = single_quoted
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let attr = caps.get(1).map(|m| m.as_str()).unwrap_or("src");
            let value = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            if let Some(rewritten) = rewrite_url_value_for_target(value, base, target) {
                format!("{attr}='{rewritten}'")
            } else {
                caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
            }
        })
        .into_owned();

    let out = unquoted
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let attr = caps.get(1).map(|m| m.as_str()).unwrap_or("src");
            let value = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            if let Some(rewritten) = rewrite_url_value_for_target(value, base, target) {
                format!("{attr}=\"{rewritten}\"")
            } else {
                caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
            }
        })
        .into_owned();

    let out = srcset_dq
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let attr = caps.get(1).map(|m| m.as_str()).unwrap_or("srcset");
            let value = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            format!("{attr}=\"{}\"", rewrite_srcset_value(value, base, target))
        })
        .into_owned();

    let out = srcset_sq
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let attr = caps.get(1).map(|m| m.as_str()).unwrap_or("srcset");
            let value = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            format!("{attr}='{}'", rewrite_srcset_value(value, base, target))
        })
        .into_owned();

    let out = style_attr_dq
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let attr = caps.get(1).map(|m| m.as_str()).unwrap_or("style");
            let value = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            format!(
                "{attr}=\"{}\"",
                rewrite_css_proxy_root_urls_for_target(value, base, target)
            )
        })
        .into_owned();

    let out = style_attr_sq
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let attr = caps.get(1).map(|m| m.as_str()).unwrap_or("style");
            let value = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            format!(
                "{attr}='{}'",
                rewrite_css_proxy_root_urls_for_target(value, base, target)
            )
        })
        .into_owned();

    let out = meta_csp
        .replace_all(&out, "http-equiv=\"x-agena-stripped-csp\"")
        .into_owned();

    crossorigin_creds
        .replace_all(&out, "crossorigin=\"anonymous\"")
        .into_owned()
}

fn rewrite_html_markup_chunk(chunk: &str, base: &str, target: Option<&Url>) -> String {
    if chunk.is_empty() {
        return String::new();
    }

    let bytes = chunk.as_bytes();
    let len = bytes.len();
    let mut out = String::with_capacity(len + 64);
    let mut idx = 0;

    while idx < len {
        let Some(rel_lt) = chunk[idx..].find('<') else {
            out.push_str(&chunk[idx..]);
            break;
        };
        let tag_start = idx + rel_lt;
        out.push_str(&chunk[idx..tag_start]);

        if bytes
            .get(tag_start + 1)
            .is_some_and(u8::is_ascii_alphabetic)
        {
            let mut cursor = tag_start + 2;
            let mut in_quote: Option<u8> = None;
            let mut tag_end = None;
            while cursor < len {
                let b = bytes[cursor];
                if let Some(q) = in_quote {
                    if b == q {
                        in_quote = None;
                    }
                } else if b == b'"' || b == b'\'' {
                    in_quote = Some(b);
                } else if b == b'>' {
                    tag_end = Some(cursor + 1);
                    break;
                }
                cursor += 1;
            }
            if let Some(end) = tag_end {
                out.push_str(&rewrite_html_open_tag(&chunk[tag_start..end], base, target));
                idx = end;
                continue;
            }
        }

        out.push('<');
        idx = tag_start + 1;
    }

    out
}

pub(super) fn rewrite_html_proxy_root_urls_for_target(
    html: &str,
    proxy_base_path: &str,
    target: Option<&Url>,
) -> String {
    let base = normalize_proxy_base_path(proxy_base_path);
    if base.is_empty() {
        return html.to_string();
    }

    static BLOCK_TAG: OnceLock<Regex> = OnceLock::new();
    let block_tag = BLOCK_TAG.get_or_init(|| {
        Regex::new(
            r"(?is)(<!--.*?-->)|(<script\b[^>]*>)(.*?)(</script>)|(<style\b[^>]*>)(.*?)(</style>)",
        )
        .expect("preview proxy html comment/script/style partition regex")
    });

    let mut out = String::with_capacity(html.len() + 256);
    let mut last_end = 0;

    for caps in block_tag.captures_iter(html) {
        let Some(full_match) = caps.get(0) else {
            continue;
        };
        out.push_str(&rewrite_html_markup_chunk(
            &html[last_end..full_match.start()],
            &base,
            target,
        ));
        if let Some(comment) = caps.get(1) {
            out.push_str(comment.as_str());
        } else if let Some(script_open) = caps.get(2) {
            let raw_open = script_open.as_str();
            let body = caps.get(3).map(|m| m.as_str()).unwrap_or("");
            let close = caps.get(4).map(|m| m.as_str()).unwrap_or("</script>");
            let rewritten_open = rewrite_html_markup_chunk(raw_open, &base, target);
            out.push_str(&rewritten_open);
            if body.trim().is_empty() {
                out.push_str(body);
            } else {
                match classify_script_tag_type(raw_open) {
                    ScriptBodyKind::DataOrSkip => out.push_str(body),
                    ScriptBodyKind::ImportMap => {
                        if let Some(rewritten_json) = rewrite_importmap_json(body, &base, target) {
                            out.push_str(&rewritten_json);
                        } else {
                            out.push_str(body);
                        }
                    }
                    ScriptBodyKind::ExecutableJs => {
                        out.push_str(&rewrite_js_proxy_root_urls_for_target(body, &base, target));
                    }
                }
            }
            out.push_str(close);
        } else if let Some(style_open) = caps.get(5) {
            let raw_open = style_open.as_str();
            let body = caps.get(6).map(|m| m.as_str()).unwrap_or("");
            let close = caps.get(7).map(|m| m.as_str()).unwrap_or("</style>");
            let rewritten_open = rewrite_html_markup_chunk(raw_open, &base, target);
            out.push_str(&rewritten_open);
            out.push_str(&rewrite_css_proxy_root_urls_for_target(body, &base, target));
            out.push_str(close);
        }
        last_end = full_match.end();
    }

    out.push_str(&rewrite_html_markup_chunk(&html[last_end..], &base, target));
    out
}

pub(super) fn is_html_content_type(value: &HeaderValue) -> bool {
    let Ok(raw) = value.to_str() else {
        return false;
    };
    let lower = raw.trim().to_ascii_lowercase();
    lower.starts_with("text/html") || lower.starts_with("application/xhtml+xml")
}

pub(super) fn is_css_content_type(value: &HeaderValue) -> bool {
    let Ok(raw) = value.to_str() else {
        return false;
    };
    raw.trim().to_ascii_lowercase().starts_with("text/css")
}

pub(super) fn is_js_content_type(value: &HeaderValue) -> bool {
    let Ok(raw) = value.to_str() else {
        return false;
    };
    let mime = raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    matches!(
        mime.as_str(),
        "text/javascript"
            | "application/javascript"
            | "application/x-javascript"
            | "text/ecmascript"
            | "application/ecmascript"
    )
}

pub(super) fn rewrite_css_proxy_root_urls_for_target(
    css: &str,
    proxy_base_path: &str,
    target: Option<&Url>,
) -> String {
    let base = normalize_proxy_base_path(proxy_base_path);
    if base.is_empty() {
        return css.to_string();
    }

    static URL_DQ: OnceLock<Regex> = OnceLock::new();
    static URL_SQ: OnceLock<Regex> = OnceLock::new();
    static URL_BARE: OnceLock<Regex> = OnceLock::new();
    static IMPORT_DQ: OnceLock<Regex> = OnceLock::new();
    static IMPORT_SQ: OnceLock<Regex> = OnceLock::new();

    let url_dq = URL_DQ.get_or_init(|| {
        Regex::new(r#"(?i)url\(\s*"([^"]+)"\s*\)"#)
            .expect("preview proxy css rewrite regex (double-quoted)")
    });
    let url_sq = URL_SQ.get_or_init(|| {
        Regex::new(r#"(?i)url\(\s*'([^']+)'\s*\)"#)
            .expect("preview proxy css rewrite regex (single-quoted)")
    });
    let url_bare = URL_BARE.get_or_init(|| {
        Regex::new(r#"(?i)url\(\s*([^"')\s][^)\s]*)\s*\)"#)
            .expect("preview proxy css rewrite regex (bare)")
    });
    let import_dq = IMPORT_DQ.get_or_init(|| {
        Regex::new(r#"(?i)(@import\s+)"([^"]+)""#)
            .expect("preview proxy css @import regex (double-quoted)")
    });
    let import_sq = IMPORT_SQ.get_or_init(|| {
        Regex::new(r#"(?i)(@import\s+)'([^']+)'"#)
            .expect("preview proxy css @import regex (single-quoted)")
    });

    let out = url_dq
        .replace_all(css, |caps: &regex::Captures<'_>| {
            let value = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            if let Some(rewritten) = rewrite_url_value_for_target(value, &base, target) {
                format!("url(\"{rewritten}\")")
            } else {
                caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
            }
        })
        .into_owned();

    let out = url_sq
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let value = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            if let Some(rewritten) = rewrite_url_value_for_target(value, &base, target) {
                format!("url('{rewritten}')")
            } else {
                caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
            }
        })
        .into_owned();

    let out = url_bare
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let value = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            if let Some(rewritten) = rewrite_url_value_for_target(value, &base, target) {
                format!("url({rewritten})")
            } else {
                caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
            }
        })
        .into_owned();

    let out = import_dq
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let prefix = caps.get(1).map(|m| m.as_str()).unwrap_or("@import ");
            let value = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            if let Some(rewritten) = rewrite_url_value_for_target(value, &base, target) {
                format!("{prefix}\"{rewritten}\"")
            } else {
                caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
            }
        })
        .into_owned();

    import_sq
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let prefix = caps.get(1).map(|m| m.as_str()).unwrap_or("@import ");
            let value = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            if let Some(rewritten) = rewrite_url_value_for_target(value, &base, target) {
                format!("{prefix}'{rewritten}'")
            } else {
                caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
            }
        })
        .into_owned()
}

fn rewrite_js_template_import_spec(spec: &str, base: &str, target: Option<&Url>) -> Option<String> {
    if !spec.contains("${") {
        return rewrite_url_value_for_target(spec, base, target);
    }
    let trimmed = spec.trim();
    if trimmed.starts_with('/') && !trimmed.starts_with("//") {
        return rewrite_url_value_for_target(trimmed, base, target);
    }
    let target = target?;
    let origin = target.origin().ascii_serialization();
    let rest = trimmed.strip_prefix(&origin)?;
    if rest.starts_with('/') {
        return rewrite_url_value_for_target(rest, base, Some(target));
    }
    None
}

pub(super) fn rewrite_js_proxy_root_urls_for_target(
    js: &str,
    proxy_base_path: &str,
    target: Option<&Url>,
) -> String {
    let base = normalize_proxy_base_path(proxy_base_path);
    if base.is_empty() {
        return js.to_string();
    }

    static FROM_DQ: OnceLock<Regex> = OnceLock::new();
    static FROM_SQ: OnceLock<Regex> = OnceLock::new();
    static SIDE_IMPORT_DQ: OnceLock<Regex> = OnceLock::new();
    static SIDE_IMPORT_SQ: OnceLock<Regex> = OnceLock::new();
    static DYN_IMPORT_DQ: OnceLock<Regex> = OnceLock::new();
    static DYN_IMPORT_SQ: OnceLock<Regex> = OnceLock::new();
    static DYN_IMPORT_BT: OnceLock<Regex> = OnceLock::new();
    static META_URL_DQ: OnceLock<Regex> = OnceLock::new();
    static META_URL_SQ: OnceLock<Regex> = OnceLock::new();

    let from_dq = FROM_DQ.get_or_init(|| {
        Regex::new(
            r#"(\b(?:import|export)(?:(?:\s+[A-Za-z0-9_$])|(?:\s*[*\{]))[A-Za-z0-9_$*,\s{}]*?\bfrom\s*)"([^"\r\n]+)""#,
        )
        .expect("preview proxy js from-import regex (dq)")
    });
    let from_sq = FROM_SQ.get_or_init(|| {
        Regex::new(
            r#"(\b(?:import|export)(?:(?:\s+[A-Za-z0-9_$])|(?:\s*[*\{]))[A-Za-z0-9_$*,\s{}]*?\bfrom\s*)'([^'\r\n]+)'"#,
        )
        .expect("preview proxy js from-import regex (sq)")
    });
    let side_import_dq = SIDE_IMPORT_DQ.get_or_init(|| {
        Regex::new(r#"(^|(?:[;\r\n{}]|\*/)\s*)(import\s*)"([^"\r\n]+)""#)
            .expect("preview proxy js side-effect import regex (dq)")
    });
    let side_import_sq = SIDE_IMPORT_SQ.get_or_init(|| {
        Regex::new(r#"(^|(?:[;\r\n{}]|\*/)\s*)(import\s*)'([^'\r\n]+)'"#)
            .expect("preview proxy js side-effect import regex (sq)")
    });
    let dyn_import_dq = DYN_IMPORT_DQ.get_or_init(|| {
        Regex::new(r#"(\bimport\s*\(\s*)"([^"\r\n]+)"(\s*(?:,|\)))"#)
            .expect("preview proxy js dynamic import regex (dq)")
    });
    let dyn_import_sq = DYN_IMPORT_SQ.get_or_init(|| {
        Regex::new(r#"(\bimport\s*\(\s*)'([^'\r\n]+)'(\s*(?:,|\)))"#)
            .expect("preview proxy js dynamic import regex (sq)")
    });
    let dyn_import_bt = DYN_IMPORT_BT.get_or_init(|| {
        Regex::new(r"(\bimport\s*\(\s*)`([^`\r\n]+)`(\s*(?:,|\)))")
            .expect("preview proxy js dynamic import regex (backtick)")
    });
    let meta_url_dq = META_URL_DQ.get_or_init(|| {
        Regex::new(r#"(\bnew\s+URL\s*\(\s*)"([^"\r\n]+)"(\s*,\s*import\.meta\.url\s*\))"#)
            .expect("preview proxy js import.meta.url regex (dq)")
    });
    let meta_url_sq = META_URL_SQ.get_or_init(|| {
        Regex::new(r#"(\bnew\s+URL\s*\(\s*)'([^'\r\n]+)'(\s*,\s*import\.meta\.url\s*\))"#)
            .expect("preview proxy js import.meta.url regex (sq)")
    });

    let out = from_dq
        .replace_all(js, |caps: &regex::Captures<'_>| {
            let pre = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let spec = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            if let Some(rewritten) = rewrite_url_value_for_target(spec, &base, target) {
                format!("{pre}\"{rewritten}\"")
            } else {
                caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
            }
        })
        .into_owned();

    let out = from_sq
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let pre = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let spec = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            if let Some(rewritten) = rewrite_url_value_for_target(spec, &base, target) {
                format!("{pre}'{rewritten}'")
            } else {
                caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
            }
        })
        .into_owned();

    let out = side_import_dq
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let lead = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let kw = caps.get(2).map(|m| m.as_str()).unwrap_or("import ");
            let spec = caps.get(3).map(|m| m.as_str()).unwrap_or("");
            if let Some(rewritten) = rewrite_url_value_for_target(spec, &base, target) {
                format!("{lead}{kw}\"{rewritten}\"")
            } else {
                caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
            }
        })
        .into_owned();

    let out = side_import_sq
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let lead = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let kw = caps.get(2).map(|m| m.as_str()).unwrap_or("import ");
            let spec = caps.get(3).map(|m| m.as_str()).unwrap_or("");
            if let Some(rewritten) = rewrite_url_value_for_target(spec, &base, target) {
                format!("{lead}{kw}'{rewritten}'")
            } else {
                caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
            }
        })
        .into_owned();

    let out = dyn_import_dq
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let pre = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let spec = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let post = caps.get(3).map(|m| m.as_str()).unwrap_or(")");
            if let Some(rewritten) = rewrite_url_value_for_target(spec, &base, target) {
                format!("{pre}\"{rewritten}\"{post}")
            } else {
                caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
            }
        })
        .into_owned();

    let out = dyn_import_sq
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let pre = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let spec = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let post = caps.get(3).map(|m| m.as_str()).unwrap_or(")");
            if let Some(rewritten) = rewrite_url_value_for_target(spec, &base, target) {
                format!("{pre}'{rewritten}'{post}")
            } else {
                caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
            }
        })
        .into_owned();

    let out = dyn_import_bt
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let pre = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let spec = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let post = caps.get(3).map(|m| m.as_str()).unwrap_or(")");
            if let Some(rewritten) = rewrite_js_template_import_spec(spec, &base, target) {
                format!("{pre}`{rewritten}`{post}")
            } else {
                caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
            }
        })
        .into_owned();

    let out = meta_url_dq
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let pre = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let spec = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let post = caps.get(3).map(|m| m.as_str()).unwrap_or("");
            if let Some(rewritten) = rewrite_url_value_for_target(spec, &base, target) {
                format!("{pre}\"{rewritten}\"{post}")
            } else {
                caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
            }
        })
        .into_owned();

    meta_url_sq
        .replace_all(&out, |caps: &regex::Captures<'_>| {
            let pre = caps.get(1).map(|m| m.as_str()).unwrap_or("");
            let spec = caps.get(2).map(|m| m.as_str()).unwrap_or("");
            let post = caps.get(3).map(|m| m.as_str()).unwrap_or("");
            if let Some(rewritten) = rewrite_url_value_for_target(spec, &base, target) {
                format!("{pre}'{rewritten}'{post}")
            } else {
                caps.get(0).map(|m| m.as_str()).unwrap_or("").to_string()
            }
        })
        .into_owned()
}

fn is_loopback_host(host: Host<&str>) -> bool {
    match host {
        Host::Domain(domain) => domain.eq_ignore_ascii_case("localhost"),
        Host::Ipv4(ipv4) => ipv4.octets() == [127, 0, 0, 1],
        Host::Ipv6(ipv6) => ipv6.is_loopback(),
    }
}

pub(super) fn is_same_loopback_origin(left: &Url, right: &Url) -> bool {
    if left.scheme() != right.scheme() {
        return false;
    }
    let left_port = left.port_or_known_default();
    let right_port = right.port_or_known_default();
    if left_port.is_none() || right_port.is_none() {
        return false;
    }
    if left_port != right_port {
        return false;
    }
    let Some(left_host) = left.host() else {
        return false;
    };
    let Some(right_host) = right.host() else {
        return false;
    };
    is_loopback_host(left_host) && is_loopback_host(right_host)
}

#[cfg(test)]
pub(super) fn try_rewrite_location_header(
    raw: &str,
    proxy_base_path: &str,
    target: &Url,
) -> Option<String> {
    try_rewrite_location_header_for_request(raw, None, proxy_base_path, target)
}

pub(super) fn try_rewrite_location_header_for_request(
    raw: &str,
    request_url: Option<&Url>,
    proxy_base_path: &str,
    target: &Url,
) -> Option<String> {
    let base = normalize_proxy_base_path(proxy_base_path);
    if base.is_empty() {
        return None;
    }

    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }

    if trimmed.starts_with(&base) || trimmed.starts_with(PREVIEW_PROXY_BASE_PREFIX) {
        return None;
    }

    if let Some(rewritten) = rewrite_url_value_for_target(trimmed, &base, Some(target)) {
        return Some(rewritten);
    }

    let request_url = request_url?;
    let resolved = request_url.join(trimmed).ok()?;
    if !matches!(resolved.scheme(), "http" | "https") {
        return None;
    }
    if resolved.origin() != target.origin() && !is_same_loopback_origin(&resolved, target) {
        return None;
    }

    let mut rewritten = map_target_path_to_proxy(resolved.path(), &base, Some(target));
    if let Some(query) = resolved.query() {
        rewritten.push('?');
        rewritten.push_str(query);
    }
    if let Some(fragment) = resolved.fragment() {
        rewritten.push('#');
        rewritten.push_str(fragment);
    }
    Some(rewritten)
}

async fn response_from_upstream_for_session(
    upstream: reqwest::Response,
    proxy_base_path: &str,
    target: &Url,
) -> ApiResult<Response> {
    let status = StatusCode::from_u16(upstream.status().as_u16())
        .map_err(|err| AppError::internal(format!("invalid upstream status code: {err}")))?;

    let upstream_headers = upstream.headers().clone();
    let can_rewrite = status != StatusCode::PARTIAL_CONTENT
        && !upstream_headers.contains_key(header::CONTENT_RANGE)
        && upstream_headers
            .get_all(header::CONTENT_ENCODING)
            .iter()
            .all(|value| {
                value
                    .to_str()
                    .is_ok_and(|value| value.eq_ignore_ascii_case("identity"))
            });
    let should_rewrite_html = can_rewrite
        && upstream_headers
            .get(header::CONTENT_TYPE)
            .is_some_and(is_html_content_type);
    let should_rewrite_css = can_rewrite
        && upstream_headers
            .get(header::CONTENT_TYPE)
            .is_some_and(is_css_content_type);
    let should_rewrite_js = can_rewrite
        && upstream_headers
            .get(header::CONTENT_TYPE)
            .is_some_and(is_js_content_type);

    let mut response_headers = HeaderMap::new();
    copy_safe_response_headers(&upstream_headers, &mut response_headers);

    let final_upstream_url = upstream.url().clone();
    if let Some(value) = upstream_headers
        .get(header::LOCATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| {
            try_rewrite_location_header_for_request(
                value,
                Some(&final_upstream_url),
                proxy_base_path,
                target,
            )
        })
        .and_then(|value| HeaderValue::from_str(&value).ok())
    {
        response_headers.insert(header::LOCATION, value);
    }

    if should_rewrite_html || should_rewrite_css || should_rewrite_js {
        let bytes = read_control_proxy_document(upstream, Duration::from_secs(15)).await?;
        let text = String::from_utf8_lossy(&bytes);
        let rewritten = if should_rewrite_html {
            rewrite_html_proxy_root_urls_for_target(&text, proxy_base_path, Some(target))
        } else if should_rewrite_css {
            rewrite_css_proxy_root_urls_for_target(&text, proxy_base_path, Some(target))
        } else {
            rewrite_js_proxy_root_urls_for_target(&text, proxy_base_path, Some(target))
        };

        response_headers.remove(header::CONTENT_LENGTH);
        response_headers.remove(header::ETAG);
        response_headers.remove(header::LAST_MODIFIED);

        let mut response = Response::new(Body::from(rewritten));
        *response.status_mut() = status;
        *response.headers_mut() = response_headers;
        return Ok(add_preview_frame_headers(response));
    }

    let mut response = Response::new(Body::from_stream(upstream.bytes_stream()));
    *response.status_mut() = status;
    *response.headers_mut() = response_headers;
    Ok(add_preview_frame_headers(response))
}

pub(super) async fn read_control_proxy_document(
    mut upstream: reqwest::Response,
    timeout: Duration,
) -> ApiResult<Vec<u8>> {
    tokio::time::timeout(timeout, async move {
        const MAX_REWRITE_BYTES: usize = 8 * 1024 * 1024;
        let mut bytes = Vec::new();
        while let Some(chunk) = upstream.chunk().await.map_err(|err| {
            AppError::bad_gateway(format!("failed to read preview upstream response: {err}"))
        })? {
            if bytes.len().saturating_add(chunk.len()) > MAX_REWRITE_BYTES {
                return Err(AppError::bad_gateway(
                    "control preview document exceeds the 8 MiB rewrite limit; use isolated preview access",
                ));
            }
            bytes.extend_from_slice(&chunk);
        }
        Ok(bytes)
    })
    .await
    .map_err(|_| AppError::bad_gateway("control preview document body timed out; use isolated preview access"))?
}

async fn proxy_preview_session_websocket(
    state: std::sync::Arc<AppState>,
    mut parts: axum::http::request::Parts,
    path: Option<String>,
    target: Url,
    original_uri: Uri,
    record: PreviewSessionRecord,
) -> ApiResult<Response> {
    let websocket = WebSocketUpgrade::from_request_parts(&mut parts, &state)
        .await
        .map_err(|err| AppError::bad_request(format!("invalid websocket upgrade: {err}")))?
        .max_message_size(128 * 1024 * 1024)
        .max_frame_size(128 * 1024 * 1024);

    let build_ws_req = |attempt_target: &Url| -> ApiResult<_> {
        let upstream_url =
            websocket_target_url(attempt_target, path.as_deref(), original_uri.query());
        let mut upstream_request = upstream_url.as_str().into_client_request().map_err(|err| {
            AppError::bad_gateway(format!("invalid upstream websocket URL: {err}"))
        })?;
        apply_filtered_websocket_headers(upstream_request.headers_mut(), &parts.headers)?;
        Ok((upstream_url, upstream_request))
    };

    let (primary_url, primary_req) = build_ws_req(&target)?;
    let mut alt_reqs = Vec::new();
    for alt_target in super::gateway::alternate_loopback_targets(&target) {
        alt_reqs.push(build_ws_req(&alt_target)?.1);
    }

    let (upstream_socket, upstream_response) =
        tokio::time::timeout(Duration::from_secs(10), async {
            match super::gateway::connect_preview_ws_upstream(primary_req, true).await {
                Ok(pair) => Ok(pair),
                Err(primary_err) => {
                    if matches!(primary_err, tokio_tungstenite::tungstenite::Error::Io(_)) {
                        for alt_req in alt_reqs {
                            if let Ok(pair) =
                                super::gateway::connect_preview_ws_upstream(alt_req, true).await
                            {
                                return Ok(pair);
                            }
                        }
                    }
                    Err(primary_err)
                }
            }
        })
        .await
        .map_err(|_| AppError::bad_gateway("preview websocket connection timed out"))?
        .map_err(|err| {
            AppError::bad_gateway(format!(
                "failed to connect websocket preview target {primary_url}: {err}"
            ))
        })?;

    let websocket = if let Some(protocol) = upstream_response
        .headers()
        .get(header::SEC_WEBSOCKET_PROTOCOL)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        websocket.protocols([protocol.to_string()])
    } else {
        websocket
    };

    Ok(add_preview_frame_headers(websocket.on_upgrade(
        move |socket| async move {
            tokio::select! {
                _ = bridge_websocket(socket, upstream_socket) => {},
                _ = wait_for_preview_change(state, record) => {},
            }
        },
    )))
}

pub(super) async fn bridge_websocket(
    downstream: WebSocket,
    upstream: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
) {
    let (mut downstream_sender, mut downstream_receiver) = downstream.split();
    let (mut upstream_sender, mut upstream_receiver) = upstream.split();

    let downstream_to_upstream = async {
        while let Some(message) = downstream_receiver.next().await {
            let message = match message {
                Ok(message) => message,
                Err(error) => {
                    tracing::debug!(
                        diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                            "preview WebSocket downstream receive failed",
                            &error,
                        ),
                        "preview WebSocket downstream disconnected"
                    );
                    break;
                }
            };
            let message = downstream_message_to_upstream(message);
            if let Err(error) = upstream_sender.send(message).await {
                tracing::debug!(
                    diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                        "preview WebSocket upstream send failed",
                        &error,
                    ),
                    "preview WebSocket upstream disconnected"
                );
                break;
            }
        }
        if let Err(error) = upstream_sender.close().await {
            tracing::debug!(
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "preview WebSocket upstream close failed",
                    &error,
                ),
                "preview WebSocket upstream did not close cleanly"
            );
        }
    };

    let upstream_to_downstream = async {
        while let Some(message) = upstream_receiver.next().await {
            let message = match message {
                Ok(message) => message,
                Err(error) => {
                    tracing::debug!(
                        diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                            "preview WebSocket upstream receive failed",
                            &error,
                        ),
                        "preview WebSocket upstream disconnected"
                    );
                    break;
                }
            };
            let Some(message) = upstream_message_to_downstream(message) else {
                continue;
            };
            if let Err(error) = downstream_sender.send(message).await {
                tracing::debug!(
                    diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                        "preview WebSocket downstream send failed",
                        &error,
                    ),
                    "preview WebSocket downstream disconnected"
                );
                break;
            }
        }
        if let Err(error) = downstream_sender.close().await {
            tracing::debug!(
                diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                    "preview WebSocket downstream close failed",
                    &error,
                ),
                "preview WebSocket downstream did not close cleanly"
            );
        }
    };

    tokio::select! {
        _ = downstream_to_upstream => {}
        _ = upstream_to_downstream => {}
    }
}

fn downstream_message_to_upstream(message: Message) -> TungsteniteMessage {
    match message {
        Message::Text(text) => TungsteniteMessage::Text(text.to_string().into()),
        Message::Binary(bytes) => TungsteniteMessage::Binary(bytes),
        Message::Ping(bytes) => TungsteniteMessage::Ping(bytes),
        Message::Pong(bytes) => TungsteniteMessage::Pong(bytes),
        Message::Close(frame) => {
            TungsteniteMessage::Close(frame.map(|frame| TungsteniteCloseFrame {
                code: frame.code.into(),
                reason: frame.reason.to_string().into(),
            }))
        }
    }
}

fn upstream_message_to_downstream(message: TungsteniteMessage) -> Option<Message> {
    match message {
        TungsteniteMessage::Text(text) => Some(Message::Text(text.to_string().into())),
        TungsteniteMessage::Binary(bytes) => Some(Message::Binary(bytes)),
        TungsteniteMessage::Ping(bytes) => Some(Message::Ping(bytes)),
        TungsteniteMessage::Pong(bytes) => Some(Message::Pong(bytes)),
        TungsteniteMessage::Close(frame) => Some(Message::Close(frame.map(|frame| {
            axum::extract::ws::CloseFrame {
                code: frame.code.into(),
                reason: frame.reason.to_string().into(),
            }
        }))),
        TungsteniteMessage::Frame(_) => None,
    }
}

pub(super) fn apply_filtered_websocket_headers(
    to: &mut HeaderMap,
    from: &HeaderMap,
) -> ApiResult<()> {
    for (name, value) in from {
        if should_strip_request_header(name) || super::gateway::hop_header(name, from) {
            continue;
        }
        if is_websocket_handshake_header(name) {
            if name == header::SEC_WEBSOCKET_PROTOCOL {
                to.append(name, value.clone());
            }
            continue;
        }
        to.append(name, value.clone());
    }
    Ok(())
}

pub(super) fn filtered_request_headers(from: &HeaderMap) -> HeaderMap {
    let mut to = HeaderMap::new();
    for (name, value) in from {
        if should_strip_request_header(name) || super::gateway::hop_header(name, from) {
            continue;
        }
        to.append(name, value.clone());
    }
    to
}

async fn create_server_preview_session(
    state: &Arc<AppState>,
    body: WorkspacePreviewSessionCreateBody,
) -> ApiResult<PreviewSessionRecord> {
    let WorkspacePreviewSessionCreateBody {
        id,
        directory,
        run_directory,
        agena_session_id,
        command,
        args,
        logs_path,
        target_url,
    } = body;
    let target = validate_preview_target_url(&target_url)?;
    state
        .workspace_preview_registry
        .create_server_session(PreviewSessionCreateRequest {
            id,
            directory,
            run_directory,
            agena_session_id,
            command,
            args,
            logs_path,
            target_url: target,
        })
        .await
}

async fn discover_preview_target() -> ApiResult<Option<Url>> {
    let client = preview_probe_client()?;
    for candidate in preview_probe_candidates() {
        let Ok(response) = client.get(candidate.clone()).send().await else {
            continue;
        };

        if response.status().is_success() || response.status().is_redirection() {
            return Ok(Some(candidate));
        }
    }
    Ok(None)
}

fn preview_probe_candidates() -> Vec<Url> {
    PREVIEW_DISCOVERY_PORTS
        .iter()
        .flat_map(|port| {
            PREVIEW_DISCOVERY_HOSTS
                .iter()
                .map(move |host| format!("http://{host}:{port}/"))
        })
        .filter_map(|candidate| Url::parse(&candidate).ok())
        .collect()
}

fn preview_probe_client() -> ApiResult<reqwest::Client> {
    reqwest::Client::builder()
        // Discovery probes only target this machine. A shell proxy must not
        // intercept them when NO_PROXY is absent.
        .no_proxy()
        .danger_accept_invalid_certs(true)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_millis(350))
        .timeout(Duration::from_millis(700))
        .build()
        .map_err(|err| AppError::internal_error_with_context("build preview probe client", &err))
}

async fn response_from_upstream(upstream: reqwest::Response) -> ApiResult<Response> {
    let status = StatusCode::from_u16(upstream.status().as_u16())
        .map_err(|err| AppError::internal(format!("invalid upstream status code: {err}")))?;

    let mut response_headers = HeaderMap::new();
    copy_safe_response_headers(upstream.headers(), &mut response_headers);
    let mut response = Response::new(Body::from_stream(upstream.bytes_stream()));
    *response.status_mut() = status;
    *response.headers_mut() = response_headers;
    Ok(add_preview_frame_headers(response))
}

fn preview_proxy_client() -> ApiResult<reqwest::Client> {
    static CLIENT: OnceLock<Result<reqwest::Client, String>> = OnceLock::new();
    CLIENT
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
        .cloned()
        .map_err(|error| AppError::internal(format!("build preview proxy client: {error}")))
}

fn add_preview_frame_headers(mut response: Response) -> Response {
    // Authenticated control-origin endpoints are data bridges. If opened as documents,
    // enforce an opaque sandbox even outside the workbench iframe.
    super::gateway::apply_frame_headers(response.headers_mut(), "'self'", true);
    // A reachable app may correctly require its own cookies or return an
    // application error. Diagnostics must distinguish that from control API
    // authentication failures and a proxy that never reached the upstream.
    response
        .headers_mut()
        .insert("x-agena-preview-upstream", HeaderValue::from_static("1"));
    response
}

pub(super) fn copy_safe_response_headers(from: &HeaderMap, to: &mut HeaderMap) {
    for (name, value) in from {
        if should_strip_response_header(name) || super::gateway::hop_header(name, from) {
            continue;
        }
        to.append(name, value.clone());
    }
}

fn should_strip_request_header(header_name: &HeaderName) -> bool {
    let key = header_name.as_str().to_ascii_lowercase();
    matches!(
        key.as_str(),
        "accept-encoding"
            | "authorization"
            | "connection"
            | "content-length"
            | "cookie"
            | "host"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn should_strip_response_header(header_name: &HeaderName) -> bool {
    let key = header_name.as_str().to_ascii_lowercase();
    matches!(
        key.as_str(),
        "connection"
            | "content-length"
            | "keep-alive"
            | "proxy-authenticate"
            | "proxy-authorization"
            | "set-cookie"
            | "te"
            | "trailer"
            | "transfer-encoding"
            | "upgrade"
    )
}

fn is_websocket_handshake_header(header_name: &HeaderName) -> bool {
    let key = header_name.as_str().to_ascii_lowercase();
    key.starts_with("sec-websocket-")
}

pub(super) fn is_websocket_upgrade_request(
    headers: &HeaderMap,
    method: &axum::http::Method,
) -> bool {
    if method != axum::http::Method::GET {
        return false;
    }

    let has_upgrade = headers
        .get_all(header::UPGRADE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|part| part.trim().eq_ignore_ascii_case("websocket"));
    let has_connection_upgrade = headers
        .get_all(header::CONNECTION)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|part| part.trim().eq_ignore_ascii_case("upgrade"));

    has_upgrade && (has_connection_upgrade || !headers.contains_key(header::CONNECTION))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rewrites_non_loopback_location_and_form_action_for_direct_target_proxies() {
        let target = Url::parse("http://192.168.1.50:8080/").unwrap();
        let req_url = Url::parse("http://192.168.1.50:8080/login").unwrap();
        let rewritten = try_rewrite_location_header(
            "http://192.168.1.50:8080/app/login?next=1#top",
            "/_preview/tok123/",
            &target,
        );
        assert_eq!(
            rewritten.as_deref(),
            Some("/_preview/tok123/app/login?next=1#top")
        );

        // Scheme-relative and parent-relative `../` redirects stay inside `/_preview/{token}/`.
        assert_eq!(
            try_rewrite_location_header_for_request(
                "//192.168.1.50:8080/dashboard",
                Some(&req_url),
                "/_preview/tok123/",
                &target,
            )
            .as_deref(),
            Some("/_preview/tok123/dashboard")
        );
        assert_eq!(
            try_rewrite_location_header_for_request(
                "../dashboard?ok=1",
                Some(&req_url),
                "/_preview/tok123/",
                &target,
            )
            .as_deref(),
            Some("/_preview/tok123/dashboard?ok=1")
        );

        let foreign = try_rewrite_location_header(
            "https://other.example.com/out",
            "/_preview/tok123/",
            &target,
        );
        assert_eq!(foreign, None);

        let html = r#"<head><meta http-equiv="Content-Security-Policy" content="default-src 'self'"><style>@import "/reset.css"; .hero{background:url(http://192.168.1.50:8080/bg.png)}</style><script type="importmap">{"imports":{"three":"/vendor/three.js"}}</script><script type="module">import RefreshRuntime from "/@react-refresh"; import "/src/main.css";</script></head><form action="/submit"><button formaction="http://192.168.1.50:8080/alt"></button><img srcset="/img/c_fill,w_400/a.png 1x, http://192.168.1.50:8080/img/b.png 2x" crossorigin="use-credentials"><video poster="/thumb.jpg"></video></form>"#;
        let rewritten_html =
            rewrite_html_proxy_root_urls_for_target(html, "/_preview/tok123/", Some(&target));
        assert!(rewritten_html.contains(r#"http-equiv="x-agena-stripped-csp""#));
        assert!(rewritten_html.contains(r#"@import "/_preview/tok123/reset.css""#));
        assert!(rewritten_html.contains(r#"url(/_preview/tok123/bg.png)"#));
        assert!(rewritten_html.contains(r#"/_preview/tok123/vendor/three.js"#));
        assert!(rewritten_html.contains(r#"from "/_preview/tok123/@react-refresh""#));
        assert!(rewritten_html.contains(r#"import "/_preview/tok123/src/main.css""#));
        assert!(rewritten_html.contains(r#"action="/_preview/tok123/submit""#));
        assert!(rewritten_html.contains(r#"formaction="/_preview/tok123/alt""#));
        assert!(rewritten_html.contains(
            r#"srcset="/_preview/tok123/img/c_fill,w_400/a.png 1x, /_preview/tok123/img/b.png 2x""#
        ));
        assert!(rewritten_html.contains(r#"crossorigin="anonymous""#));
        assert!(rewritten_html.contains(r#"poster="/_preview/tok123/thumb.jpg""#));

        let js = r#"import { a } from "/@vite/client";
export * from '/src/shared.js';
import "/src/global.css";
const lazy = () => import("/src/Page.tsx");
const asset = new URL('/assets/logo.svg', import.meta.url);
const external = "https://cdn.example.com/keep.js";"#;
        let rewritten_js =
            rewrite_js_proxy_root_urls_for_target(js, "/_preview/tok123/", Some(&target));
        assert!(rewritten_js.contains(r#"from "/_preview/tok123/@vite/client""#));
        assert!(rewritten_js.contains(r#"from '/_preview/tok123/src/shared.js'"#));
        assert!(rewritten_js.contains(r#"import "/_preview/tok123/src/global.css""#));
        assert!(rewritten_js.contains(r#"import("/_preview/tok123/src/Page.tsx")"#));
        assert!(
            rewritten_js
                .contains(r#"new URL('/_preview/tok123/assets/logo.svg', import.meta.url)"#)
        );
        assert!(rewritten_js.contains(r#"https://cdn.example.com/keep.js"#));
    }

    #[test]
    fn control_proxy_filters_connection_nominated_headers_both_directions() {
        let mut input = HeaderMap::new();
        input.append(
            header::CONNECTION,
            HeaderValue::from_static("keep-alive, x-request-hop"),
        );
        input.append(
            header::CONNECTION,
            HeaderValue::from_static("X-Another-Hop"),
        );
        input.insert("x-request-hop", HeaderValue::from_static("remove"));
        input.insert("x-another-hop", HeaderValue::from_static("remove"));
        input.insert("x-app-header", HeaderValue::from_static("preserve"));
        input.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer workbench"),
        );
        input.insert(header::COOKIE, HeaderValue::from_static("workbench=value"));
        input.insert(
            header::SEC_WEBSOCKET_PROTOCOL,
            HeaderValue::from_static("vite-hmr"),
        );
        let request = filtered_request_headers(&input);
        assert!(!request.contains_key("x-request-hop"));
        assert!(!request.contains_key("x-another-hop"));
        assert!(!request.contains_key(header::AUTHORIZATION));
        assert!(!request.contains_key(header::COOKIE));
        assert_eq!(request["x-app-header"], "preserve");
        let mut websocket = HeaderMap::new();
        apply_filtered_websocket_headers(&mut websocket, &input).unwrap();
        assert!(!websocket.contains_key("x-request-hop"));
        assert!(!websocket.contains_key("x-another-hop"));
        assert_eq!(websocket[header::SEC_WEBSOCKET_PROTOCOL], "vite-hmr");
        let mut response = HeaderMap::new();
        copy_safe_response_headers(&input, &mut response);
        assert!(!response.contains_key("x-request-hop"));
        assert!(!response.contains_key("x-another-hop"));
        assert_eq!(response["x-app-header"], "preserve");
    }

    #[tokio::test]
    async fn control_proxy_marks_reachable_errors_and_preserves_encoded_or_partial_bodies() {
        async fn upstream(request: Request<Body>) -> Response {
            match request.uri().path() {
                "/encoded" => Response::builder()
                    .header(header::CONTENT_TYPE, "text/html")
                    .header(header::CONTENT_ENCODING, "x-test-encoding")
                    .body(Body::from(vec![0, 255, 128, 65]))
                    .unwrap(),
                "/partial" => Response::builder()
                    .status(StatusCode::PARTIAL_CONTENT)
                    .header(header::CONTENT_TYPE, "text/html")
                    .header(header::CONTENT_RANGE, "bytes 0-12/100")
                    .body(Body::from("<a href=\"/x\">"))
                    .unwrap(),
                _ => Response::builder()
                    .status(StatusCode::UNAUTHORIZED)
                    .header("x-agena-preview-upstream", "untrusted-upstream-value")
                    .body(Body::from("app login required"))
                    .unwrap(),
            }
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = Url::parse(&format!("http://{}/", listener.local_addr().unwrap())).unwrap();
        let server = tokio::spawn(async move {
            axum::serve(listener, axum::Router::new().fallback(upstream))
                .await
                .unwrap();
        });
        for (path, status, expected) in [
            (
                "error",
                StatusCode::UNAUTHORIZED,
                b"app login required".as_slice(),
            ),
            ("encoded", StatusCode::OK, &[0, 255, 128, 65][..]),
            (
                "partial",
                StatusCode::PARTIAL_CONTENT,
                b"<a href=\"/x\">".as_slice(),
            ),
        ] {
            let response = preview_proxy_client()
                .unwrap()
                .get(target.join(path).unwrap())
                .send()
                .await
                .unwrap();
            let response = response_from_upstream_for_session(
                response,
                "/api/v1/workbench/preview/s/demo/",
                &target,
            )
            .await
            .unwrap();
            assert_eq!(response.status(), status);
            assert_eq!(response.headers()["x-agena-preview-upstream"], "1");
            if path == "encoded" {
                assert_eq!(
                    response.headers()[header::CONTENT_ENCODING],
                    "x-test-encoding"
                );
            }
            if path == "partial" {
                assert_eq!(response.headers()[header::CONTENT_RANGE], "bytes 0-12/100");
            }
            assert_eq!(
                &axum::body::to_bytes(response.into_body(), 4096)
                    .await
                    .unwrap()[..],
                expected
            );
        }
        server.abort();
    }

    #[tokio::test]
    async fn control_proxy_html_rewrite_has_a_body_deadline_even_after_headers_arrive() {
        async fn upstream() -> Response {
            let body = futures_util::stream::once(async {
                Ok::<_, std::io::Error>(axum::body::Bytes::from_static(b"<html>"))
            })
            .chain(futures_util::stream::pending());
            Response::builder()
                .header(header::CONTENT_TYPE, "text/html")
                .body(Body::from_stream(body))
                .unwrap()
        }
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let target = format!("http://{}/", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            axum::serve(listener, axum::Router::new().fallback(upstream))
                .await
                .unwrap();
        });
        let upstream = preview_proxy_client()
            .unwrap()
            .get(target)
            .send()
            .await
            .unwrap();
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            read_control_proxy_document(upstream, Duration::from_millis(25)),
        )
        .await
        .expect("the control proxy rewrite must not wait indefinitely for EOF");
        assert!(result.is_err());
        server.abort();
    }

    #[test]
    fn html_and_js_rewriter_preserves_json_data_scripts_and_rewrites_htmx_and_template_imports() {
        let target = Url::parse("http://192.168.1.20:3000/").unwrap();
        let raw_html = concat!(
            "<!doctype html><html><head>",
            "<script type=\"importmap\">{\"imports\":{\"pkg\":\"/vendor/pkg.js\"}}</script>",
            "<script id=\"__NEXT_DATA__\" type=\"application/json\">{\"page\":\"/dashboard\",\"props\":{\"href\":\"/keep-json-route\",\"src\":\"http://192.168.1.20:3000/keep\"}}</script>",
            "<script type=\"module\" src=\"/entry.js\" crossorigin=\"use-credentials\"></script>",
            "<script type=\"module\">import x from \"/mod.js\"; const tpl = 'href=\"/keep-js-string\"'; const load = (n) => import(`/chunks/${n}.js`); const loadAbs = (n) => import(`http://192.168.1.20:3000/abs/${n}.js`);</script>",
            "</head><body><button hx-post=\"/api/save\" hx-get=\"http://192.168.1.20:3000/api/items\">Save</button></body></html>"
        );
        let rewritten =
            rewrite_html_proxy_root_urls_for_target(raw_html, "/_preview/tok123/", Some(&target));

        assert!(
            rewritten.contains(
                r#"<script id="__NEXT_DATA__" type="application/json">{"page":"/dashboard","props":{"href":"/keep-json-route","src":"http://192.168.1.20:3000/keep"}}</script>"#
            ),
            "JSON data script must remain untouched: {rewritten}"
        );
        assert!(
            rewritten.contains(r#"const tpl = 'href="/keep-js-string"';"#),
            "JS string literal must not be touched by HTML attribute regex: {rewritten}"
        );
        assert!(
            rewritten.contains(r#"{"imports":{"pkg":"/_preview/tok123/vendor/pkg.js"}}"#),
            "importmap must be rewritten: {rewritten}"
        );
        assert!(
            rewritten.contains(r#"src="/_preview/tok123/entry.js" crossorigin="anonymous""#),
            "opening script tag attributes must be rewritten: {rewritten}"
        );
        assert!(
            rewritten.contains("import(`/_preview/tok123/chunks/${n}.js`)")
                && rewritten.contains("import(`/_preview/tok123/abs/${n}.js`)"),
            "template-literal dynamic imports must be rewritten without percent-encoding ${{n}}: {rewritten}"
        );
        assert!(
            rewritten.contains(
                r#"hx-post="/_preview/tok123/api/save" hx-get="/_preview/tok123/api/items""#
            ),
            "HTMX attributes must be rewritten: {rewritten}"
        );
    }

    #[test]
    fn html_and_js_rewriter_handles_minified_unquoted_attrs_comments_and_whitespace_free_esm() {
        let target = Url::parse("http://127.0.0.1:5173/").unwrap();
        let minified_html = concat!(
            "<!doctype html><html><head>",
            "<!-- <script src=/commented/never-touch.js> -->",
            "<link rel=stylesheet href=/assets/index-D1a2.css>",
            "<script type=module crossorigin=use-credentials src=/assets/index-B3c4.js></script>",
            "</head><body>",
            "<button title=\"score > 0\" hx-post=/api/submit>Go</button>",
            "<pre><code>curl href=/keep-prose src=\"/keep-code\"</code></pre>",
            "</body></html>",
        );
        let rewritten_html = rewrite_html_proxy_root_urls_for_target(
            minified_html,
            "/_preview/tok999/",
            Some(&target),
        );
        assert!(
            rewritten_html.contains("<!-- <script src=/commented/never-touch.js> -->"),
            "HTML comments must remain untouched: {rewritten_html}"
        );
        assert!(
            rewritten_html.contains(r#"href="/_preview/tok999/assets/index-D1a2.css""#),
            "unquoted link href must be rewritten and quoted: {rewritten_html}"
        );
        assert!(
            rewritten_html
                .contains(r#"crossorigin="anonymous" src="/_preview/tok999/assets/index-B3c4.js""#),
            "unquoted script src and crossorigin must be rewritten: {rewritten_html}"
        );
        assert!(
            rewritten_html.contains(r#"title="score > 0" hx-post="/_preview/tok999/api/submit""#),
            "attributes after '>' inside quoted attribute values must be rewritten: {rewritten_html}"
        );
        assert!(
            rewritten_html.contains(r#"curl href=/keep-prose src="/keep-code""#),
            "text content outside HTML opening tags must not be mutated: {rewritten_html}"
        );

        let minified_js = concat!(
            "/*! Vite bundle */import\"/assets/poly.css\";",
            "import{a as b,c}from\"/assets/chunk-1.js\";",
            "import*as ns from'/assets/chunk-2.js';",
            "import React,{useState}from\"/assets/vendor.js\";",
            "export{b}from\"/assets/chunk-3.js\";",
            "export*from'/assets/chunk-4.js';",
        );
        let rewritten_js =
            rewrite_js_proxy_root_urls_for_target(minified_js, "/_preview/tok999/", Some(&target));
        for expected in [
            r#"/*! Vite bundle */import"/_preview/tok999/assets/poly.css";"#,
            r#"import{a as b,c}from"/_preview/tok999/assets/chunk-1.js";"#,
            r#"import*as ns from'/_preview/tok999/assets/chunk-2.js';"#,
            r#"import React,{useState}from"/_preview/tok999/assets/vendor.js";"#,
            r#"export{b}from"/_preview/tok999/assets/chunk-3.js";"#,
            r#"export*from'/_preview/tok999/assets/chunk-4.js';"#,
        ] {
            assert!(
                rewritten_js.contains(expected),
                "missing expected rewritten ESM `{expected}` in `{rewritten_js}`"
            );
        }
    }
}
