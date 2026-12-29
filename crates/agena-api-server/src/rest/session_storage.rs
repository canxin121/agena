use agena_storage::kernel::{
    ConfirmStorageCleanup, SessionStorageDetailQuery, SessionStorageQuery, StorageSelection,
};

use super::*;

/// HTTP handler listing storage usage summaries across sessions.
pub async fn list_session_storage(
    State(state): State<AppState>,
    AxumQuery(query): AxumQuery<SessionStorageQuery>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.service().list_session_storage(query)).await
}

/// HTTP handler returning storage usage details for a single session.
pub async fn session_storage(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session): Path<i64>,
    AxumQuery(query): AxumQuery<SessionStorageDetailQuery>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.service().session_storage(session, query)).await
}

/// HTTP handler fetching status for a session storage cleanup operation.
pub async fn session_storage_operation(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session): Path<i64>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.service().session_storage_operation(session)).await
}

/// HTTP handler previewing a session storage cleanup operation without mutating data.
pub async fn preview_session_storage(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session): Path<i64>,
    Json(selection): Json<StorageSelection>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.service().preview_session_storage(session, selection)).await
}

/// HTTP handler confirming and executing a previewed session storage cleanup operation.
pub async fn confirm_session_storage(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session): Path<i64>,
    Json(confirmation): Json<ConfirmStorageCleanup>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(
        state
            .service()
            .confirm_session_storage(session, confirmation),
    )
    .await
}

/// HTTP handler running SQLite storage reclamation (`VACUUM` / freelist compaction).
pub async fn reclaim_database_storage(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.service().reclaim_database_storage()).await
}
