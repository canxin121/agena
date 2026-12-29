use axum::http::StatusCode;
use super::{
    Event, Infallible, IntoResponse, Json, Path, ServerError, Sse, stream,
};
use agena_api::resource::{BtwRequest, BtwSessionRequest};

/// HTTP handler submitting a lightweight side ("by-the-way") question and streaming answers via SSE.
pub async fn ask_btw(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    Json(request): Json<BtwRequest>,
) -> Result<impl IntoResponse, ServerError> {
    let mut answers = state.start_btw(session_id, request).await?;
    let stream = stream! {
        while let Some(answer) = answers.recv().await {
            let done = answer.done;
            let frame = Event::default().event("btw").json_data(&answer);
            match frame {
                Ok(frame) => yield Ok::<Event, Infallible>(frame),
                Err(error) => { yield Ok(super::sse_error_event(error)); break; }
            }
            if done { break; }
        }
    };
    Ok(Sse::new(stream).keep_alive(axum::response::sse::KeepAlive::default()))
}

/// HTTP handler forking a temporary session-backed `/btw` child conversation from a parent session.
pub async fn create_btw_session(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    request: Option<Json<BtwSessionRequest>>,
) -> Result<impl IntoResponse, ServerError> {
    let title = request.and_then(|Json(body)| body.title);
    let created = state.create_btw_session(session_id, title).await?;
    Ok((StatusCode::CREATED, Json(created)))
}

/// HTTP handler cancelling and disposing a temporary `/btw` child session.
pub async fn dispose_btw_session(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
) -> Result<impl IntoResponse, ServerError> {
    state.dispose_btw_session(session_id).await?;
    Ok(StatusCode::NO_CONTENT)
}
