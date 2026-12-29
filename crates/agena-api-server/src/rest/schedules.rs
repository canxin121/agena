use agena_api::resource::ScheduledJobResource;
use axum::{Json, extract::Path, http::StatusCode};
use serde::Deserialize;
use uuid::Uuid;

use crate::error::ServerError;

#[derive(Deserialize)]
/// JSON request body for pausing or resuming a session schedule.
pub struct SchedulePauseRequest {
    paused: bool,
}

/// HTTP handler listing scheduled jobs bound to a session.
pub async fn list_session_schedules(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    headers: axum::http::HeaderMap,
) -> Result<impl axum::response::IntoResponse, ServerError> {
    let read =
        crate::revisions::ConditionalRead::new(&state, &format!("session:{session_id}:schedules"))
            .await?;
    if let Some(response) = read.not_modified(&headers) {
        return Ok(response);
    }
    read.json(
        state
            .application()
            .list_session_schedules(session_id)
            .await?,
    )
    .await
}

/// HTTP handler pausing or resuming a session schedule.
pub async fn set_session_schedule_paused(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path((session_id, schedule_id)): Path<(i64, Uuid)>,
    Json(request): Json<SchedulePauseRequest>,
) -> Result<Json<ScheduledJobResource>, ServerError> {
    Ok(Json(
        state
            .application()
            .set_session_schedule_paused(session_id, schedule_id, request.paused)
            .await?,
    ))
}

/// HTTP handler deleting a session schedule.
pub async fn delete_session_schedule(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path((session_id, schedule_id)): Path<(i64, Uuid)>,
) -> Result<StatusCode, ServerError> {
    state
        .application()
        .delete_session_schedule(session_id, schedule_id)
        .await?;
    Ok(StatusCode::NO_CONTENT)
}
