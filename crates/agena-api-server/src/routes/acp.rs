use axum::{
    Router,
    extract::DefaultBodyLimit,
    routing::{get, post},
};

use crate::{AppState, rest};

pub(crate) fn routes() -> Router<AppState> {
    let router = Router::new()
        .route("/agents", get(rest::list_external_agents))
        .route(
            "/agents/{agent}/auth",
            post(rest::external_agent_auth_by_agent).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/agents/{agent}/providers",
            get(rest::external_agent_providers_by_agent),
        )
        .route(
            "/agents/{agent}/quota",
            get(rest::external_agent_quota_by_agent),
        )
        .route(
            "/workspaces/{workspace_id}/sessions",
            post(rest::external_agent_workspace).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/sessions",
            get(rest::list_sessions).post(rest::create_session),
        )
        .route(
            "/sessions/{session_id}",
            get(rest::get_session)
                .put(rest::replace_session)
                .delete(rest::delete_session),
        )
        .route("/sessions/{session_id}/state", get(rest::get_session_state))
        .route(
            "/sessions/{session_id}/executions/{execution_id}/attempts/{attempt_generation}",
            get(rest::get_execution_attempt).delete(rest::cancel_execution_attempt),
        )
        .route(
            "/sessions/{session_id}/prompts/preview",
            get(rest::get_session_prompt_preview),
        )
        .route(
            "/sessions/{session_id}/parts",
            get(rest::list_session_parts),
        )
        .route("/sessions/{session_id}/runs", get(rest::read_session_runs))
        .route(
            "/sessions/{session_id}/message-index",
            get(rest::read_session_message_index),
        )
        .route("/sessions/{session_id}/plan", get(rest::get_session_plan))
        .route("/sessions/{session_id}/cost", get(rest::get_session_cost))
        .route(
            "/sessions/{session_id}/file-changes",
            get(rest::get_session_file_changes),
        )
        .route(
            "/sessions/{session_id}/permission",
            axum::routing::put(rest::replace_session_permission),
        )
        .route(
            "/sessions/{session_id}/agent-session",
            post(rest::external_agent_session).layer(DefaultBodyLimit::max(32 * 1024)),
        )
        .route(
            "/sessions/{session_id}/agent-options",
            post(rest::external_agent_options).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/sessions/{session_id}/agent-auth",
            get(rest::external_agent_live_auth)
                .post(rest::external_agent_auth)
                .layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/sessions/{session_id}/agent-providers",
            get(rest::external_agent_providers),
        )
        .route(
            "/sessions/{session_id}/agent-work",
            get(rest::list_external_agent_work)
                .post(rest::cancel_external_agent_work)
                .layer(DefaultBodyLimit::max(1024)),
        )
        .route(
            "/sessions/{session_id}/agent-steer",
            post(rest::steer_external_agent).layer(DefaultBodyLimit::max(256 * 1024)),
        )
        .route(
            "/sessions/{session_id}/messages",
            post(rest::submit_message).layer(DefaultBodyLimit::max(96 * 1024 * 1024)),
        )
        .route(
            "/sessions/{session_id}/steer",
            post(rest::steer_input).layer(DefaultBodyLimit::max(96 * 1024 * 1024)),
        )
        .route("/sessions/{session_id}/continue", post(rest::continue_run))
        .route("/sessions/{session_id}/clear", post(rest::clear_session))
        .route("/sessions/{session_id}/cancel", post(rest::cancel_run))
        .route("/sessions/{session_id}/fork", post(rest::fork_session))
        .route(
            "/sessions/{session_id}/btw",
            post(rest::ask_btw).layer(DefaultBodyLimit::max(64 * 1024)),
        )
        .route(
            "/sessions/{session_id}/btw/session",
            post(rest::create_btw_session)
                .delete(rest::dispose_btw_session)
                .layer(DefaultBodyLimit::max(32 * 1024)),
        )
        .route("/sessions/{session_id}/rewind", post(rest::rewind_session))
        .route(
            "/sessions/{session_id}/queue/{execution_id}",
            get(rest::queued_message_for_edit)
                .put(rest::edit_queued_message)
                .delete(rest::delete_queued_message),
        )
        .route(
            "/sessions/{session_id}/queue/{execution_id}/take",
            post(rest::take_queued_message),
        )
        .route(
            "/sessions/{session_id}/queue/{execution_id}/steer",
            post(rest::steer_queued_message),
        )
        .route(
            "/sessions/{session_id}/queue/pause",
            post(rest::set_message_queue_paused),
        )
        .route(
            "/sessions/{session_id}/queue/clear",
            post(rest::clear_message_queue),
        )
        .route(
            "/sessions/{session_id}/user-input-replies",
            post(rest::reply_user_input),
        )
        .route(
            "/sessions/{session_id}/permission-replies",
            post(rest::reply_permission),
        )
        .route(
            "/sessions/{session_id}/interactive/{request_id}/present",
            post(rest::mark_interactive_request_presented),
        )
        .route(
            "/sessions/{session_id}/changes/stream",
            get(rest::stream_session_changes),
        )
        .route(
            "/sessions/{session_id}/content/{resource_id}",
            get(rest::read_content),
        )
        .route(
            "/sessions/{session_id}/content/{resource_id}/text",
            get(rest::read_content_text),
        )
        .route(
            "/sessions/{session_id}/content/{resource_id}/stream",
            get(rest::stream_content),
        )
        .route(
            "/sessions/{session_id}/parts/{part_id}/tool-sections/{section}",
            get(rest::get_session_tool_detail),
        )
        .route(
            "/sessions/{session_id}/shell/processes",
            get(rest::list_shell_processes),
        )
        .route(
            "/sessions/{session_id}/shell/processes/{process_id}",
            get(rest::get_shell_process).delete(rest::stop_shell_process),
        )
        .route(
            "/sessions/{session_id}/inline-ui/{reference}/live",
            get(rest::read_inline_ui_snapshot),
        )
        .route(
            "/sessions/{session_id}/inline-ui/{reference}/stream",
            get(rest::stream_inline_ui),
        )
        .route(
            "/sessions/{session_id}/inline-ui/{reference}",
            get(rest::read_inline_ui_reference),
        )
        .route("/sessions/{session_id}/export", get(rest::export_session))
        .route(
            "/sessions/{session_id}/media",
            get(rest::download_session_media_file),
        )
        .route(
            "/permission-rules",
            get(rest::list_permission_rules).post(rest::create_permission_rule),
        )
        .route(
            "/permission-rules/batch",
            post(rest::batch_permission_rules),
        )
        .route(
            "/permission-rules/{rule_id}",
            get(rest::get_permission_rule)
                .put(rest::replace_permission_rule)
                .delete(rest::delete_permission_rule),
        )
        .route(
            "/permission-rules/{rule_id}/revoke",
            post(rest::revoke_permission_rule),
        )
        .route(
            "/sessions/{session_id}/attachments",
            post(rest::upload_session_file).layer(DefaultBodyLimit::max(72 * 1024 * 1024)),
        )
        .route(
            "/sessions/{session_id}/storage",
            get(rest::session_storage),
        )
        .route(
            "/sessions/{session_id}/storage/operation",
            get(rest::session_storage_operation),
        )
        .route(
            "/sessions/{session_id}/storage/preview",
            post(rest::preview_session_storage).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/sessions/{session_id}/storage/cleanup",
            post(rest::confirm_session_storage).layer(DefaultBodyLimit::max(16 * 1024)),
        )
        .route(
            "/sessions/{session_id}/schedules",
            get(rest::list_session_schedules),
        )
        .route(
            "/sessions/{session_id}/schedules/{schedule_id}",
            axum::routing::patch(rest::set_session_schedule_paused)
                .delete(rest::delete_session_schedule),
        )
        .route(
            "/sessions/{session_id}/working-directories",
            get(rest::list_working_directories)
                .post(rest::register_working_directory)
                .delete(rest::remove_working_directory),
        )
        .route(
            "/sessions/{session_id}/checkpoints",
            get(rest::list_session_checkpoints),
        )
        .route(
            "/sessions/{session_id}/checkpoints/{entry_id}/diff",
            get(rest::get_session_checkpoint_diff),
        )
        .route(
            "/sessions/{session_id}/parts/{part_id}/mcp-app",
            get(rest::get_mcp_app_document)
                .post(rest::request_mcp_app)
                .layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .route(
            "/sessions/{session_id}/parts/{part_id}/mcp-app/{catalog}/changes",
            get(rest::watch_mcp_app_catalog),
        )
        .route(
            "/sessions/{session_id}/parts/{part_id}/mcp-app/views",
            post(rest::open_mcp_app_view).layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .route(
            "/sessions/{session_id}/parts/{part_id}/mcp-app/views/{view}",
            axum::routing::put(rest::update_mcp_app_view)
                .delete(rest::close_mcp_app_view)
                .layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .route(
            "/sessions/{session_id}/parts/{part_id}/mcp-app/views/{view}/calls",
            get(rest::poll_mcp_app_view_calls),
        )
        .route(
            "/sessions/{session_id}/parts/{part_id}/mcp-app/views/{view}/calls/{call}",
            post(rest::reply_mcp_app_view_call).layer(DefaultBodyLimit::max(128 * 1024)),
        )
        .route(
            "/sessions/{session_id}/parts/{part_id}/mcp-app/views/{view}/server",
            post(rest::request_mcp_app_server).layer(DefaultBodyLimit::max(128 * 1024)),
        );
    #[cfg(feature = "sse")]
    let router = router.route("/changes/stream", get(crate::sse::handler));
    router.layer(axum::middleware::map_response(
        |mut response: axum::response::Response| async move {
            response.headers_mut().insert(
                axum::http::header::CACHE_CONTROL,
                axum::http::HeaderValue::from_static("no-store"),
            );
            response
        },
    ))
}
