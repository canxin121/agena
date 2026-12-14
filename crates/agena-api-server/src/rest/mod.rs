//! REST handlers for the Studio/Web surface. These endpoints intentionally
//! return the plain JSON resources the current web client already consumes,
//! while WS/SSE protocol traffic continues to route through `dispatch`.

use std::{convert::Infallible, future::Future};

use agena_api::{
    commands::UpsertPermissionRuleParams,
    resource::{PermissionReply, UserInputReply},
};
use agena_application::dto::{
    CommandRequestContext, GitCommitRequest, GitPullRequestCreateRequest, GitStageRequest,
    HealthResponse, ItemsResponse, MemoryWriteRequest, OperatorToolInvokeRequest,
    PermissionRuleBatchRequest, PermissionRuleRevokeRequest, PluginLogListQuery,
    PluginSettingsUpdateRequest, PluginToolInvokeRequest, RuntimeBackgroundTaskCancelResponse,
    RuntimeBackgroundTaskStartResponse, SearchPaginationQuery, SessionCreateRequest,
    SessionListQuery, SessionReplyRequestBody, SessionRewindRequestBody, SessionRunRequest,
    SessionRunRequestBody, SessionUpdateRequest, WorkspaceFileDownloadQuery,
    WorkspaceFileTreeQuery, WorkspaceFileUploadRequest, WorkspaceListQuery, WorkspacePathRequest,
    WorkspaceResolveRequest,
};
use async_stream::stream;
use axum::{
    Json,
    extract::{Path, Query as AxumQuery, State},
    http::{HeaderMap, header::IF_MATCH},
    response::{
        IntoResponse,
        sse::{Event, Sse},
    },
};
use serde::Deserialize;

use crate::{error::ServerError, state::AppState};
use agena_application::ApplicationError;

pub(crate) fn server_error_from_application(error: ApplicationError) -> ServerError {
    ServerError::from(error)
}

mod assistant;
mod bot;
mod browser;
pub use bot::*;
pub use browser::*;
mod attachment_response;
mod auth;
mod content;
mod conversations;
mod file_changes;
mod git;
mod marketplace;
mod mcp_apps;
mod mcp_connections;
mod memory;
mod model_catalog;
pub(crate) mod notifications;
mod operator;
mod permissions;
mod plugins;
mod providers;
mod revisions;
mod runs;
mod schedules;
mod session_processes;
mod session_storage;
mod sessions;
mod settings;
mod skills;
pub use assistant::*;
mod workspaces;

pub use file_changes::*;
pub use mcp_apps::*;
pub use mcp_connections::*;
pub use permissions::*;
pub use runs::*;
pub use schedules::*;
pub use session_processes::*;
pub use session_storage::*;
pub use sessions::*;
pub use settings::*;
pub use skills::*;
pub use workspaces::*;

pub use auth::*;
pub use content::*;
pub use conversations::*;
pub use git::*;
pub use marketplace::*;
pub use memory::*;
pub use notifications::*;
pub use operator::*;
pub use plugins::*;
pub use providers::*;
pub use revisions::*;

pub use model_catalog::*;

#[derive(Debug, Clone, Deserialize, Default)]
/// Query for the ordered session-parts snapshot.
#[serde(deny_unknown_fields)]
pub struct SessionPartListQuery {
    pub sections: Option<String>,
    #[serde(default)]
    pub run_ids: Option<String>,
    /// Comma-separated loaded part identities. This exact-membership read
    /// is bounded to 256 ids and cannot be combined with pagination.
    pub ids: Option<String>,
    #[serde(default)]
    pub limit: Option<u64>,
    #[serde(default)]
    pub cursor: Option<String>,
    /// UI language for human headlines. Stored part data stays English.
    #[serde(default)]
    pub locale: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
/// Compatibility options for the live session-change stream.
pub struct SessionChangeStreamQuery {
    /// Legacy metadata-version hint. It cannot establish transcript freshness;
    /// every connection receives the current bounded session snapshot.
    #[serde(default)]
    pub since_version: Option<i64>,
    /// UI language for human headlines. Stored part data stays English.
    #[serde(default)]
    pub locale: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
/// Query for one lazily loaded tool-call detail section.
#[serde(deny_unknown_fields)]
pub struct ToolDetailSectionQuery {
    /// UI language for the human presentation headline. Stored data stays
    /// English.
    #[serde(default)]
    pub locale: Option<String>,
}

pub use agena_api::management::UsageQuery as UsageStatsHttpQuery;

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
/// Body of a session fork request.
pub struct SessionForkRequestBody {
    #[serde(default)]
    pub conversation_mode: Option<agena_domain::ConversationMode>,
    /// Fork point. `None` clones the entire history; otherwise clones
    /// every event up to and including the last one tied to this message id.
    #[serde(default)]
    pub at_message_id: Option<i64>,
    #[serde(default)]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
/// Body of a session clear request.
pub struct SessionClearRequestBody {
    /// `context_only` keeps the transcript readable and restarts only the
    /// model's prompt window. `history` (the default) clears the transcript
    /// too. Neither mode deletes stored history.
    pub mode: Option<SessionClearRequestMode>,
}

#[derive(Debug, Clone, Copy, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
/// How much of a conversation a clear hides.
pub enum SessionClearRequestMode {
    History,
    ContextOnly,
}

impl SessionClearRequestBody {
    /// Returns `true` when the request only asks for contextual metadata without full payloads.
    pub fn context_only(&self) -> bool {
        self.mode == Some(SessionClearRequestMode::ContextOnly)
    }
}

/// HTTP handler for `GET /api/v1/health`, returning server identity and liveness status.
pub async fn health(State(state): State<AppState>) -> Result<impl IntoResponse, ServerError> {
    let status = state.runtime_snapshot_summary().await;
    Ok(Json(HealthResponse {
        status: "ok".to_owned(),
        generation: status.generation,
        loaded_at: status.loaded_at,
        database_connected: true,
        server: state.server().clone(),
        os: Some(std::env::consts::OS.to_owned()),
    }))
}

async fn json_http<T: serde::Serialize + Send + 'static>(
    future: impl Future<Output = Result<T, ApplicationError>>,
) -> Result<axum::response::Response, ServerError> {
    crate::json_codec::response(future.await.map_err(server_error_from_application)?).await
}

async fn json_http_found<T: serde::Serialize + Send + 'static>(
    future: impl Future<Output = Result<Option<T>, ApplicationError>>,
    not_found: impl FnOnce() -> String,
) -> Result<axum::response::Response, ServerError> {
    let value = future
        .await
        .map_err(server_error_from_application)?
        .ok_or_else(|| {
            ServerError::not_found_with_diagnostic("The resource was not found.", not_found())
        })?;
    crate::json_codec::response(value).await
}

fn items_json<T>(items: Vec<T>) -> Json<ItemsResponse<T>> {
    Json(ItemsResponse { items })
}

fn runtime_background_task_start_response(
    start: agena_runtime::RuntimeBackgroundTaskStart,
) -> RuntimeBackgroundTaskStartResponse {
    RuntimeBackgroundTaskStartResponse {
        started: start.started,
        task: agena_application::dto::runtime_background_task_resource(start.task),
    }
}

fn runtime_background_task_cancel_response(
    task: agena_runtime::RuntimeBackgroundTask,
) -> RuntimeBackgroundTaskCancelResponse {
    RuntimeBackgroundTaskCancelResponse {
        task: agena_application::dto::runtime_background_task_resource(task),
    }
}

/// Lightweight liveness probe — returns 200 OK with a static body.
/// No application state is touched. Suitable for k8s livenessProbe.
pub async fn healthz() -> impl IntoResponse {
    (axum::http::StatusCode::OK, "ok")
}

/// Readiness probe — returns 200 once the runtime snapshot is loaded.
pub async fn readyz(State(state): State<AppState>) -> impl IntoResponse {
    if state.runtime_snapshot_summary().await.generation > 0 {
        (axum::http::StatusCode::OK, "ready")
    } else {
        (axum::http::StatusCode::SERVICE_UNAVAILABLE, "loading")
    }
}

/// Process-wide counters surfaced via `/metrics`. These are intentionally
/// lightweight (raw atomics + bucket histograms, no real meter provider)
/// until a richer metrics backend is wired up.
pub(crate) static METRIC_HTTP_REQUESTS: portable_atomic::AtomicU64 =
    portable_atomic::AtomicU64::new(0);
pub(crate) static METRIC_RUNTIME_RELOADS: portable_atomic::AtomicU64 =
    portable_atomic::AtomicU64::new(0);
pub(crate) static METRIC_HTTP_DURATION_SUM_MICROS: portable_atomic::AtomicU64 =
    portable_atomic::AtomicU64::new(0);
/// Buckets in microseconds: 1ms, 5ms, 10ms, 50ms, 100ms, 500ms, 1s, 5s, 10s, +Inf
pub(crate) static HTTP_LATENCY_BUCKETS_US: [u64; 9] = [
    1_000, 5_000, 10_000, 50_000, 100_000, 500_000, 1_000_000, 5_000_000, 10_000_000,
];
pub(crate) static METRIC_HTTP_LATENCY_BUCKETS: [portable_atomic::AtomicU64; 10] = [
    portable_atomic::AtomicU64::new(0),
    portable_atomic::AtomicU64::new(0),
    portable_atomic::AtomicU64::new(0),
    portable_atomic::AtomicU64::new(0),
    portable_atomic::AtomicU64::new(0),
    portable_atomic::AtomicU64::new(0),
    portable_atomic::AtomicU64::new(0),
    portable_atomic::AtomicU64::new(0),
    portable_atomic::AtomicU64::new(0),
    portable_atomic::AtomicU64::new(0),
];
pub(crate) static METRIC_PROCESS_START_UNIX: std::sync::OnceLock<u64> = std::sync::OnceLock::new();

/// Record one HTTP request latency observation. Called by the
/// request-counting middleware in `lib.rs`.
pub(crate) fn record_http_latency(elapsed_us: u64) {
    use std::sync::atomic::Ordering;
    METRIC_HTTP_DURATION_SUM_MICROS.fetch_add(elapsed_us, Ordering::Relaxed);
    let mut bucket = HTTP_LATENCY_BUCKETS_US.len();
    for (idx, threshold) in HTTP_LATENCY_BUCKETS_US.iter().enumerate() {
        if elapsed_us <= *threshold {
            bucket = idx;
            break;
        }
    }
    METRIC_HTTP_LATENCY_BUCKETS[bucket].fetch_add(1, Ordering::Relaxed);
}

fn process_start_unix() -> u64 {
    *METRIC_PROCESS_START_UNIX.get_or_init(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or_default()
    })
}

/// Minimal Prometheus-style metrics endpoint. Exposes a handful of process
/// counters today plus an HTTP latency histogram; richer metrics (provider
/// tokens, session active counts) can move to a real meter provider later.
pub async fn metrics(State(state): State<AppState>) -> impl IntoResponse {
    use std::sync::atomic::Ordering;
    let runtime_status = state.runtime_snapshot_summary().await;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or_default();
    let uptime = now.saturating_sub(process_start_unix());
    let runtime_metrics = state.runtime_metrics();

    // Histogram body — Prometheus expects cumulative counts.
    let mut hist = String::new();
    let mut cumulative: u64 = 0;
    for (idx, threshold) in HTTP_LATENCY_BUCKETS_US.iter().enumerate() {
        cumulative += METRIC_HTTP_LATENCY_BUCKETS[idx].load(Ordering::Relaxed);
        let upper_seconds = (*threshold as f64) / 1_000_000.0;
        hist.push_str(&format!(
            "agena_http_request_duration_seconds_bucket{{le=\"{:}\"}} {}\n",
            upper_seconds, cumulative
        ));
    }
    cumulative +=
        METRIC_HTTP_LATENCY_BUCKETS[HTTP_LATENCY_BUCKETS_US.len()].load(Ordering::Relaxed);
    hist.push_str(&format!(
        "agena_http_request_duration_seconds_bucket{{le=\"+Inf\"}} {}\n",
        cumulative
    ));
    let total_count = cumulative;
    let total_sum_us = METRIC_HTTP_DURATION_SUM_MICROS.load(Ordering::Relaxed);
    hist.push_str(&format!(
        "agena_http_request_duration_seconds_sum {}\n",
        (total_sum_us as f64) / 1_000_000.0
    ));
    hist.push_str(&format!(
        "agena_http_request_duration_seconds_count {}\n",
        total_count
    ));

    let body = format!(
        "# HELP agena_runtime_generation monotonically-increasing config generation\n\
         # TYPE agena_runtime_generation counter\n\
         agena_runtime_generation {generation}\n\
         # HELP agena_runtime_reloads_total total runtime reloads observed\n\
         # TYPE agena_runtime_reloads_total counter\n\
         agena_runtime_reloads_total {reloads}\n\
         # HELP agena_http_requests_total total HTTP requests handled by api-server\n\
         # TYPE agena_http_requests_total counter\n\
         agena_http_requests_total {requests}\n\
         # HELP agena_http_request_duration_seconds HTTP request duration histogram\n\
         # TYPE agena_http_request_duration_seconds histogram\n\
         {hist}\
         # HELP agena_provider_calls_total total provider complete/complete_stream calls\n\
         # TYPE agena_provider_calls_total counter\n\
         agena_provider_calls_total {provider_calls}\n\
         # HELP agena_provider_calls_error_total provider calls that returned an error\n\
         # TYPE agena_provider_calls_error_total counter\n\
         agena_provider_calls_error_total {provider_errors}\n\
         # HELP agena_provider_stream_total provider streaming calls observed\n\
         # TYPE agena_provider_stream_total counter\n\
         agena_provider_stream_total {provider_streams}\n\
         # HELP agena_tool_executions_total total tool invocations\n\
         # TYPE agena_tool_executions_total counter\n\
         agena_tool_executions_total {tool_total}\n\
         # HELP agena_tool_executions_error_total tool invocations that failed\n\
         # TYPE agena_tool_executions_error_total counter\n\
         agena_tool_executions_error_total {tool_errors}\n\
         # HELP agena_session_active sessions currently being processed\n\
         # TYPE agena_session_active gauge\n\
         agena_session_active {session_active}\n\
         # HELP agena_process_uptime_seconds process uptime in seconds\n\
         # TYPE agena_process_uptime_seconds gauge\n\
         agena_process_uptime_seconds {uptime}\n\
         # HELP agena_build_info build info (always 1)\n\
         # TYPE agena_build_info gauge\n\
         agena_build_info{{version=\"{version}\"}} 1\n",
        generation = runtime_status.generation,
        reloads = METRIC_RUNTIME_RELOADS.load(Ordering::Relaxed),
        requests = METRIC_HTTP_REQUESTS.load(Ordering::Relaxed),
        hist = hist,
        provider_calls = runtime_metrics.provider_calls_total,
        provider_errors = runtime_metrics.provider_calls_error,
        provider_streams = runtime_metrics.provider_stream_total,
        tool_total = runtime_metrics.tool_executions_total,
        tool_errors = runtime_metrics.tool_executions_error,
        session_active = runtime_metrics.session_active,
        uptime = uptime,
        version = env!("CARGO_PKG_VERSION"),
    );
    (
        axum::http::StatusCode::OK,
        [(
            axum::http::header::CONTENT_TYPE,
            "text/plain; version=0.0.4",
        )],
        body,
    )
}

/// HTTP handler returning the current runtime status summary.
pub async fn get_runtime_status(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(state.application().runtime_status_response().await?))
}

/// HTTP handler returning aggregated token, cost, and session usage statistics.
pub async fn get_usage_stats(
    State(state): State<AppState>,
    AxumQuery(query): AxumQuery<UsageStatsHttpQuery>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().query_usage_stats(query)).await
}

/// HTTP handler triggering an in-process configuration and runtime reload.
pub async fn reload_runtime(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ServerError> {
    let task = state
        .runtime_control()
        .start_runtime_reload_task(
            agena_runtime::RuntimeReloadCause::Manual,
            agena_runtime::RuntimeBackgroundTaskOrigin::User,
        )
        .map_err(server_error_from_runtime_background_task)?;
    if task.started {
        METRIC_RUNTIME_RELOADS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    }
    Ok(Json(runtime_background_task_start_response(task)))
}

/// HTTP handler listing active and recent runtime background tasks.
pub async fn list_runtime_background_tasks(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(items_json(
        state
            .runtime_control()
            .background_tasks()
            .into_iter()
            .map(agena_application::dto::runtime_background_task_resource)
            .collect::<Vec<agena_application::dto::RuntimeBackgroundTaskResource>>(),
    ))
}

/// HTTP handler cancelling a running runtime background task.
pub async fn cancel_runtime_background_task(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
) -> Result<impl IntoResponse, ServerError> {
    let task = state
        .runtime_control()
        .cancel_background_task(task_id.trim())
        .map_err(server_error_from_runtime_background_task)?;
    Ok(Json(runtime_background_task_cancel_response(task)))
}

/// HTTP handler fetching details for a single runtime background task.
pub async fn get_runtime_background_task(
    State(state): State<AppState>,
    Path(task_id): Path<String>,
    headers: HeaderMap,
) -> Result<impl IntoResponse, ServerError> {
    let read =
        crate::revisions::ConditionalRead::new(&state, &format!("runtime-task:{task_id}")).await?;
    if let Some(response) = read.not_modified(&headers) {
        return Ok(response);
    }
    let task = state
        .runtime_control()
        .background_tasks()
        .into_iter()
        .find(|task| task.id == task_id)
        .ok_or_else(|| ServerError::not_found("The runtime operation was not found."))?;
    read.json(agena_application::dto::runtime_background_task_resource(
        task,
    ))
    .await
}

/// HTTP handler dispatching a plugin RPC invocation.
pub async fn plugin_rpc(
    State(state): State<AppState>,
    Path(plugin_id): Path<String>,
    headers: HeaderMap,
    Json(req): Json<agena_plugin_host::sdk::rpc::Request>,
) -> Result<impl IntoResponse, ServerError> {
    let response = state
        .plugin_runtime()
        .plugin_rpc(plugin_id.as_str(), bearer_token(&headers), req)
        .await
        .map_err(|error| {
            ServerError::bad_request_with_diagnostic(
                "The plugin request could not be completed.",
                error,
            )
        })?;
    Ok(Json(response))
}

fn server_error_from_runtime_background_task(
    error: agena_runtime::RuntimeBackgroundTaskControlError,
) -> ServerError {
    agena_application::ApplicationError::from(error).into()
}

fn if_match_version(headers: &HeaderMap) -> Result<Option<i64>, ServerError> {
    let Some(value) = headers.get(IF_MATCH) else {
        return Ok(None);
    };
    let raw = value.to_str().map_err(|error| {
        ServerError::bad_request_with_diagnostic("The If-Match header is invalid.", error)
    })?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(ServerError::bad_request("If-Match header cannot be empty"));
    }
    if trimmed == "*" {
        return Err(ServerError::bad_request(
            "If-Match '*' is not supported for session version checks",
        ));
    }
    if trimmed.contains(',') {
        return Err(ServerError::bad_request(
            "If-Match must contain exactly one session version",
        ));
    }

    let version_text = trimmed
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .unwrap_or(trimmed);
    let version = version_text.parse::<i64>().map_err(|error| {
        ServerError::bad_request_with_diagnostic(
            "The If-Match header must contain a numeric session version.",
            error,
        )
    })?;

    Ok(Some(version))
}

/// Keep live SSE frames unbuffered through reverse proxies so a completed
/// response reaches both Web and TUI clients without a reload.
pub(crate) fn unbuffered_sse_response(
    mut response: axum::response::Response,
) -> axum::response::Response {
    response.headers_mut().insert(
        axum::http::header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-store, no-transform"),
    );
    response.headers_mut().insert(
        axum::http::HeaderName::from_static("x-accel-buffering"),
        axum::http::HeaderValue::from_static("no"),
    );
    response
}

#[cfg(test)]
mod sse_transport_tests {
    use super::*;

    #[test]
    fn sse_frames_disable_proxy_buffering_without_losing_event_stream_type() {
        let stream = futures_util::stream::empty::<Result<Event, std::convert::Infallible>>();
        let response = unbuffered_sse_response(Sse::new(stream).into_response());

        assert_eq!(
            response.headers()[axum::http::header::CONTENT_TYPE],
            "text/event-stream"
        );
        assert_eq!(
            response.headers()[axum::http::header::CACHE_CONTROL],
            "private, no-store, no-transform"
        );
        assert_eq!(response.headers()["x-accel-buffering"], "no");
    }
}

fn sse_error_event(diagnostic: impl std::fmt::Display) -> Event {
    let error = agena_api::ApiError::internal("The response stream could not be delivered.");
    tracing::error!(
        failure_id = %error.problem.id,
        failure_code = %error.problem.code,
        diagnostic = %diagnostic,
        "failed to serialize SSE event"
    );
    let data = serde_json::to_string(&error).unwrap_or_else(|serialization_error| {
        tracing::error!(
            diagnostic = %serialization_error,
            "failed to serialize safe SSE failure envelope"
        );
        "{\"problem\":{\"user\":{\"fallback\":\"The response could not be delivered.\"}}}"
            .to_owned()
    });
    Event::default().event("error").data(data)
}

fn bearer_token(headers: &HeaderMap) -> Option<String> {
    let raw = headers
        .get(axum::http::header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .trim();
    let mut parts = raw.split_whitespace();
    let scheme = parts.next()?;
    let token = parts.next()?;
    if !scheme.eq_ignore_ascii_case("bearer") || parts.next().is_some() {
        return None;
    }
    Some(token.to_string())
}

mod integrations;
pub use integrations::*;
