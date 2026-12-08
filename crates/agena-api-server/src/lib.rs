// macOS ld can emit a non-actionable compact-unwind diagnostic for this large
// test binary; keep test output focused on actionable Rust diagnostics.

//! # agena-api-server
//!
//! Unified HTTP, WebSocket, SSE, Unix-socket IPC, and JSON-RPC transport server
//! for Agena. This crate binds the shared `agena_api` wire contract onto
//! `agena_application::Application` and exposes Axum routers plus local
//! streaming/stdio entrypoints behind feature flags (`http`, `ws`, `sse`,
//! `ipc`, `jsonrpc`).
//!
//! ## Server Architecture & Modules
//!
//! - `state`: shared `AppState` wrapping `Application`, server identity,
//!   lazy resource revision indexing, and process-local ACP view routing.
//! - `error`: `ServerError` adapter translating `ApplicationError` and
//!   `agena_failure::Failure` into HTTP status codes and `ApiError` envelopes.
//! - `dispatch`: shared command/query dispatch helpers reused across REST,
//!   WebSocket, and IPC transports so every operation has a single semantic
//!   path.
//! - `rest`: feature-gated (`http`) REST resource handlers and metrics for
//!   sessions, workspaces, runs, files, Git, providers, plugins, MCP, skills,
//!   notifications, schedules, and operator controls.
//! - `ws`: feature-gated (`ws`) `/api/v1/ws` full-duplex WebSocket upgrade
//!   handler implementing `agena_api::ws::ClientMessage` and
//!   `agena_api::ws::ServerMessage` with multiplexed live subscriptions.
//! - `sse`: feature-gated (`sse`) `/api/v1/changes/stream` and
//!   `/api/v1/notifications/stream` Server-Sent Events endpoints.
//! - `ipc`: feature-gated (`ipc`) Unix-socket line-delimited JSON transport
//!   reusing the WebSocket protocol for local CLI/TUI clients.
//! - `jsonrpc`: feature-gated (`jsonrpc`) newline-delimited JSON-RPC 2.0
//!   app-server protocol and stdio runner.
//! - `route_catalog`: generated canonical catalog of mounted HTTP/WS/SSE
//!   routes.
//!
//! ## Router Assembly
//!
//! - `router`: mounts all enabled REST, WebSocket, SSE, and ACP routes onto a
//!   single Axum `Router` with request counting and latency recording.
//! - `transport_router`: mounts only the streaming WebSocket and SSE endpoints
//!   for hosts that supply their own REST surface.
//! - `plugin_web_asset_routes` and `channel_webhook_routes`: auxiliary routers
//!   meant to be mounted outside operator authentication middleware.
//!
//! ## Design Notes
//!
//! - Transports never poll storage; they subscribe to the runtime's live
//!   change and signal streams, while catch-up uses explicit ordered-part
//!   reads.
//! - Commands and queries route through `dispatch` so REST, WebSocket, and IPC
//!   surfaces share consistent semantics and error mapping.
//!
//! ## Architecture Position
//!
//! Server transport adapter layer mounted above the in-process application
//! facade (see [agena_docs](../agena_docs/index.html) for the workspace map).
//!
//! - **Upstream (consumed by):** the `agena` server binary entrypoint,
//!   [agena_client](../agena_client/index.html), Web UI clients, and local
//!   CLI/TUI processes over HTTP, WebSocket, SSE, Unix-socket IPC, or JSON-RPC
//!   stdio.
//! - **Downstream (depends on):**
//!   [agena_application](../agena_application/index.html),
//!   [agena_api](../agena_api/index.html),
//!   [agena_runtime](../agena_runtime/index.html),
//!   [agena_storage](../agena_storage/index.html), and
//!   [agena_domain](../agena_domain/index.html).
//! - **Boundary:** Owns Axum routers, streaming transport framing, auxiliary
//!   webhook/plugin-asset mounts, and `ServerError` translation; delegates all
//!   business logic to [agena_application](../agena_application/index.html).
//!
//! ## Quick Example
//!
//! ```rust,no_run
//! use agena_api_server::{AppState, router};
//! use agena_application::Application;
//!
//! fn build_http_app(application: Application) -> axum::Router {
//!     let state = AppState::from_application(application);
//!     router(state)
//! }
//! ```

#[cfg(feature = "http")]
mod channel_webhooks;
/// Shared command and query dispatch helpers across server transports.
pub mod dispatch;
/// Server error wrapper and HTTP status/envelope conversion.
pub mod error;
/// Unix-socket line-delimited JSON IPC transport.
#[cfg(feature = "ipc")]
pub mod ipc;
#[cfg(any(feature = "http", feature = "ws", feature = "sse"))]
mod json_codec;
/// JSON-RPC 2.0 app-server protocol types and stdio server.
#[cfg(feature = "jsonrpc")]
pub mod jsonrpc;
#[cfg(any(feature = "http", feature = "ws", feature = "sse"))]
mod live;
#[cfg(feature = "http")]
mod plugin_web;
/// HTTP/REST route handlers and transport metrics.
#[cfg(feature = "http")]
pub mod rest;
#[cfg(feature = "http")]
mod revisions;
/// Generated catalog of canonical HTTP, WebSocket, and SSE routes.
#[cfg(feature = "http")]
pub mod route_catalog;
#[cfg(feature = "http")]
mod routes;
/// Server-Sent Events handlers for live changes and notifications.
#[cfg(feature = "sse")]
pub mod sse;
/// Shared `AppState` and per-request session-scope extractors.
pub mod state;
/// Full-duplex WebSocket upgrade handler and subscription multiplexer.
#[cfg(feature = "ws")]
pub mod ws;

pub use state::AppState;

use axum::Router;
#[cfg(feature = "http")]
use axum::middleware::{self, Next};
#[cfg(any(feature = "ws", feature = "sse"))]
use axum::routing::get;

/// Increment the per-process HTTP request counter and record the
/// request duration in the latency histogram.
#[cfg(feature = "http")]
async fn count_request(req: axum::extract::Request, next: Next) -> axum::response::Response {
    rest::METRIC_HTTP_REQUESTS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let start = std::time::Instant::now();
    let response = next.run(req).await;
    let elapsed_us = start.elapsed().as_micros().min(u128::from(u64::MAX)) as u64;
    rest::record_http_latency(elapsed_us);
    response
}

/// Build the v1 axum router with every transport mounted.
pub fn router(state: AppState) -> Router {
    #[cfg(feature = "http")]
    let router = routes::router().layer(middleware::from_fn(count_request));

    #[cfg(not(feature = "http"))]
    let router = Router::new();

    #[cfg(feature = "ws")]
    let router = router.route("/api/v1/ws", get(ws::handler));

    #[cfg(feature = "sse")]
    let router = router
        .route("/api/v1/changes/stream", get(sse::handler))
        .route(
            "/api/v1/notifications/stream",
            get(sse::notifications_stream),
        );

    #[cfg(feature = "http")]
    let router = if let Ok(acp) = state.acp_state() {
        router.nest(
            "/api/v1/acp",
            routes::acp::routes()
                .layer(middleware::from_fn(count_request))
                .with_state(acp),
        )
    } else {
        router
    };

    router.with_state(state)
}

/// Build the streaming-only transport router for hosts that already mount
/// overlapping REST endpoints via another API surface.
pub fn transport_router(state: AppState) -> Router {
    let router = Router::new();

    #[cfg(feature = "ws")]
    let router = router.route("/api/v1/ws", get(ws::handler));

    #[cfg(feature = "sse")]
    let router = router
        .route("/api/v1/changes/stream", get(sse::handler))
        .route(
            "/api/v1/notifications/stream",
            get(sse::notifications_stream),
        );

    router.with_state(state)
}

/// Public immutable build resources of currently active native plugin pages.
/// Mount separately from the authenticated API router; no settings or runtime
/// operations are exposed by this router.
#[cfg(feature = "http")]
pub fn plugin_web_asset_routes() -> Router<AppState> {
    plugin_web::asset_routes()
}

/// Authentication is by the chat provider's callback signature. Mount this
/// outside operator authentication and request logging of query strings.
#[cfg(feature = "http")]
pub fn channel_webhook_routes() -> Router<AppState> {
    channel_webhooks::routes()
}
