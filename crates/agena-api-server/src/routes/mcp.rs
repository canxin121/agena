use axum::Router;
use axum::extract::DefaultBodyLimit;
use axum::routing::{get, post};

use crate::{AppState, rest};

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route(
            "/api/v1/sessions/{session_id}/parts/{part_id}/mcp-app",
            get(rest::get_mcp_app_document)
                .post(rest::request_mcp_app)
                .layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .route(
            "/api/v1/sessions/{session_id}/parts/{part_id}/mcp-app/{catalog}/changes",
            get(rest::watch_mcp_app_catalog),
        )
        .route(
            "/api/v1/sessions/{session_id}/parts/{part_id}/mcp-app/views",
            post(rest::open_mcp_app_view).layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .route(
            "/api/v1/sessions/{session_id}/parts/{part_id}/mcp-app/views/{view}",
            axum::routing::put(rest::update_mcp_app_view)
                .delete(rest::close_mcp_app_view)
                .layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .route(
            "/api/v1/sessions/{session_id}/parts/{part_id}/mcp-app/views/{view}/calls",
            get(rest::poll_mcp_app_view_calls),
        )
        .route(
            "/api/v1/sessions/{session_id}/parts/{part_id}/mcp-app/views/{view}/calls/{call}",
            post(rest::reply_mcp_app_view_call).layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .route(
            "/api/v1/sessions/{session_id}/parts/{part_id}/mcp-app/views/{view}/server",
            post(rest::request_mcp_app_server).layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .route(
            "/api/v1/mcp-connections",
            get(rest::list_mcp_connections).post(rest::create_mcp_connection),
        )
        .route(
            "/api/v1/mcp-connections/import/preview",
            post(rest::preview_mcp_import).layer(DefaultBodyLimit::max(5 * 1024 * 1024)),
        )
        .route(
            "/api/v1/mcp-connections/import",
            post(rest::import_mcp_connections).layer(DefaultBodyLimit::max(5 * 1024 * 1024)),
        )
        .route(
            "/api/v1/mcp-connections/bridge/enabled",
            axum::routing::put(rest::set_mcp_bridge_enabled),
        )
        .route(
            "/api/v1/mcp-connections/{id}",
            get(rest::get_mcp_connection)
                .put(rest::update_mcp_connection)
                .delete(rest::delete_mcp_connection),
        )
        .route(
            "/api/v1/mcp-connections/{id}/enabled",
            axum::routing::put(rest::set_mcp_connection_enabled),
        )
        .route(
            "/api/v1/mcp-connections/{id}/reconnect",
            post(rest::reconnect_mcp_connection),
        )
        .route(
            "/api/v1/mcp-connections/{id}/test",
            post(rest::test_mcp_connection),
        )
        .route(
            "/api/v1/mcp-connections/{id}/capabilities",
            get(rest::mcp_connection_capabilities),
        )
        .route(
            "/api/v1/mcp-connections/{id}/resource",
            post(rest::read_mcp_connection_resource),
        )
        .route(
            "/api/v1/mcp-connections/{id}/prompt",
            post(rest::get_mcp_connection_prompt),
        )
        .route(
            "/api/v1/mcp-connections/{id}/credential",
            axum::routing::put(rest::set_mcp_connection_credential)
                .delete(rest::clear_mcp_connection_credential),
        )
        .route(
            "/api/v1/mcp-connections/{id}/auth/start",
            post(rest::start_mcp_connection_auth),
        )
        .route(
            "/api/v1/mcp-connections/{id}/auth/complete",
            post(rest::complete_mcp_connection_auth),
        )
        .route(
            "/api/v1/mcp-connections/{id}/auth/device/start",
            post(rest::start_mcp_connection_device_auth),
        )
        .route(
            "/api/v1/mcp-connections/{id}/auth/device/poll",
            post(rest::poll_mcp_connection_device_auth),
        )
        .route(
            "/api/v1/mcp-connections/{id}/auth",
            axum::routing::delete(rest::clear_mcp_connection_auth),
        )
        .route("/api/v1/mcp/tasks", get(rest::list_mcp_tasks))
        .route(
            "/api/v1/mcp/tasks/{local_id}/resume",
            post(rest::resume_mcp_task),
        )
        .route(
            "/api/v1/mcp/tasks/{local_id}/cancel",
            post(rest::cancel_mcp_task),
        )
        .route("/plugin-rpc/{plugin_id}", post(rest::plugin_rpc))
}
