use agena_domain::ProcessSummary;
use axum::{Json, extract::Path};

use crate::error::ServerError;

fn process_response(process: Option<ProcessSummary>) -> Result<Json<ProcessSummary>, ServerError> {
    process
        .map(Json)
        .ok_or_else(|| ServerError::not_found("The process was not found."))
}

/// HTTP handler listing active and recent shell processes owned by a session.
pub async fn list_shell_processes(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
) -> Json<Vec<ProcessSummary>> {
    Json(state.runtime_control().session_processes(session_id))
}

/// HTTP handler fetching details for a single session shell process.
pub async fn get_shell_process(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path((session_id, id)): Path<(i64, String)>,
) -> Result<Json<ProcessSummary>, ServerError> {
    process_response(state.runtime_control().session_process(session_id, &id))
}

/// HTTP handler stopping a running session shell process.
pub async fn stop_shell_process(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path((session_id, id)): Path<(i64, String)>,
) -> Result<Json<ProcessSummary>, ServerError> {
    let process = state
        .runtime_control()
        .stop_session_process(session_id, &id)
        .await
        .map_err(agena_application::ApplicationError::from)?;
    process_response(process)
}
