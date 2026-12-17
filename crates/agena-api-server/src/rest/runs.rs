//! Generic run membership windows. Display policies belong to clients.
use crate::error::ServerError;
use axum::{
    extract::{Path, Query},
    http::HeaderMap,
};
use serde::Deserialize;

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
/// Query parameters specifying cursor and limit bounds when reading session runs.
pub struct RunWindowQuery {
    pub sections: Option<String>,
    pub limit: Option<u64>,
    pub part_limit: Option<u64>,
    pub cursor: Option<String>,
    /// UI language for human headlines. Stored part data stays English.
    #[serde(default)]
    pub locale: Option<String>,
    /// Continue fetching older runs until this part/entry ID is included (capped at 64 runs).
    #[serde(default)]
    pub until_part_id: Option<i64>,
    /// Continue fetching older runs until this 1-based user message ordinal is included (capped at 64 runs).
    #[serde(default)]
    pub until_user_message_ordinal: Option<u64>,
}

/// HTTP handler returning a paginated list of runs recorded for a session.
pub async fn read_session_runs(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    Query(query): Query<RunWindowQuery>,
    headers: HeaderMap,
) -> Result<impl axum::response::IntoResponse, ServerError> {
    let read =
        crate::revisions::ConditionalRead::new(&state, &format!("session:{session_id}:parts"))
            .await?;
    if let Some(response) = read.not_modified(&headers) {
        return Ok(response);
    }
    let mut resource = state
        .application()
        .read_runs(agena_api::queries::ReadRunsParams {
            session_id,
            limit: query.limit,
            part_limit: query.part_limit,
            cursor: query.cursor,
            sections: query
                .sections
                .as_deref()
                .map(|v| v.split(',').map(str::parse).collect::<Result<Vec<_>, _>>())
                .transpose()
                .map_err(|_| ServerError::bad_request("Unknown Part section."))?
                .unwrap_or_default(),
            until_part_id: query.until_part_id,
            until_user_message_ordinal: query.until_user_message_ordinal,
        })
        .await?;
    agena_application::part_locale::localize_part_headlines(
        &mut resource.parts,
        query.locale.as_deref(),
    );
    read.json(resource).await
}

/// HTTP handler returning the lightweight ordered navigation index of all
/// visible message boundaries in a session.
pub async fn read_session_message_index(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    headers: HeaderMap,
) -> Result<impl axum::response::IntoResponse, ServerError> {
    let read =
        crate::revisions::ConditionalRead::new(&state, &format!("session:{session_id}:parts"))
            .await?;
    if let Some(response) = read.not_modified(&headers) {
        return Ok(response);
    }
    let resource = state.application().read_message_index(session_id).await?;
    read.json(resource).await
}
