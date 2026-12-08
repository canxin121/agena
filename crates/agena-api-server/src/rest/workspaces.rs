static UPLOAD_BUFFERS: agena_async::BlockingPool = agena_async::BlockingPool::new(2);

/// HTTP handler listing registered workspaces.
pub async fn list_workspaces(
    State(state): State<AppState>,
    AxumQuery(query): AxumQuery<WorkspaceListQuery>,
    headers: axum::http::HeaderMap,
) -> Result<impl IntoResponse, ServerError> {
    let key = if query.include_session_count {
        "workspaces"
    } else {
        "workspaces:catalog"
    };
    let read = crate::revisions::ConditionalRead::new(&state, key).await?;
    if let Some(response) = read.not_modified(&headers) {
        return Ok(response);
    }
    Ok(read.headers(
        json_http(state.service().list_workspaces(query))
            .await?
            .into_response(),
    ))
}

#[derive(serde::Deserialize)]
/// Query parameters controlling workspace statistics inclusion.
pub struct WorkspaceStatsQuery {
    ids: String,
}

/// Only requested directories are counted. Multiple dirty directories share
/// one bounded request without retransmitting the workspace catalog.
pub async fn workspace_session_stats(
    State(state): State<AppState>,
    AxumQuery(query): AxumQuery<WorkspaceStatsQuery>,
) -> Result<impl IntoResponse, ServerError> {
    let mut ids = query
        .ids
        .split(',')
        .map(str::parse::<i64>)
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| ServerError::bad_request("ids must contain positive workspace ids"))?;
    if ids.len() > 128 || ids.iter().any(|id| *id <= 0) {
        return Err(ServerError::bad_request(
            "At most 128 positive workspace ids are allowed",
        ));
    }
    ids.sort_unstable();
    ids.dedup();
    let revisions = state.revisions()?;
    revisions.refresh_durable(&state).await?;
    // Capture each token before the projection to preserve a trailing update
    // if a mutation races this batch.
    let tokens = ids
        .iter()
        .map(|id| (*id, revisions.token(&format!("workspace:{id}:stats"))))
        .collect::<std::collections::HashMap<_, _>>();
    let stats = state
        .session_kernel()?
        .reader
        .workspace_statistics(&ids)
        .await
        .map_err(|error| ServerError::internal_error(&error))?;
    Ok(Json(serde_json::json!({"items": ids.into_iter().map(|id| {
        let row = stats.get(&id).copied().unwrap_or_default();
        serde_json::json!({"workspace_id": id, "revision": tokens[&id], "stats": {
            "total": row.total, "roots": row.roots, "pinned": row.pinned,
            "running": row.running, "attention": row.attention,
        }})
    }).collect::<Vec<_>>()})))
}

/// HTTP handler fetching a single workspace resource by id.
pub async fn get_workspace(
    State(state): State<AppState>,
    Path(workspace_id): Path<i64>,
) -> Result<impl IntoResponse, ServerError> {
    json_http_found(state.service().get_workspace(workspace_id), || {
        format!("workspace not found: {workspace_id}")
    })
    .await
}

/// HTTP handler registering a new workspace.
pub async fn create_workspace(
    State(state): State<AppState>,
    Json(request): Json<WorkspacePathRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.service().create_workspace(request)).await
}

/// HTTP handler resolving an existing workspace by path or creating one if absent.
pub async fn resolve_workspace(
    State(state): State<AppState>,
    Json(request): Json<WorkspaceResolveRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.service().resolve_workspace(request)).await
}

/// HTTP handler updating mutable metadata for a workspace.
pub async fn replace_workspace(
    State(state): State<AppState>,
    Path(workspace_id): Path<i64>,
    Json(request): Json<WorkspacePathRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.service().replace_workspace(workspace_id, request)).await
}

/// HTTP handler deleting a workspace registration.
pub async fn delete_workspace(
    State(state): State<AppState>,
    Path(workspace_id): Path<i64>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.service().delete_workspace(workspace_id)).await
}

/// HTTP handler listing the directory tree inside a workspace.
pub async fn list_workspace_files(
    State(state): State<AppState>,
    Path(workspace_id): Path<i64>,
    AxumQuery(query): AxumQuery<WorkspaceFileTreeQuery>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.service().list_workspace_files(workspace_id, query)).await
}

#[derive(Default, serde::Deserialize)]
/// Query parameters carrying filename and content-type metadata for binary uploads.
pub struct BinaryUploadQuery {
    filename: Option<String>,
    mime: Option<String>,
}

/// HTTP handler uploading a file attachment into a workspace.
pub async fn upload_workspace_file(
    State(state): State<AppState>,
    Path(workspace_id): Path<i64>,
    AxumQuery(query): AxumQuery<BinaryUploadQuery>,
    request: axum::extract::Request,
) -> Result<impl IntoResponse, ServerError> {
    if request
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .eq_ignore_ascii_case("application/octet-stream")
        })
    {
        let filename = query
            .filename
            .ok_or_else(|| ServerError::bad_request("The uploaded file needs a filename."))?;
        let bytes = axum::body::to_bytes(request.into_body(), 50 * 1024 * 1024)
            .await
            .map_err(|error| ServerError::bad_request_error(&error))?;
        let bytes = UPLOAD_BUFFERS
            .run(move || bytes.to_vec())
            .await
            .map_err(|error| ServerError::internal_error(&error))?;
        json_http(state.service().upload_workspace_file_bytes(
            workspace_id,
            filename,
            query.mime,
            bytes,
        ))
        .await
    } else {
        use axum::extract::FromRequest;
        let Json(request) = Json::<WorkspaceFileUploadRequest>::from_request(request, &state)
            .await
            .map_err(|error| ServerError::bad_request_error(&error))?;
        json_http(state.service().upload_workspace_file(workspace_id, request)).await
    }
}

/// HTTP handler uploading a file attachment into a session.
pub async fn upload_session_file(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    AxumQuery(query): AxumQuery<BinaryUploadQuery>,
    request: axum::extract::Request,
) -> Result<impl IntoResponse, ServerError> {
    if request
        .headers()
        .get(axum::http::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value
                .split(';')
                .next()
                .unwrap_or_default()
                .trim()
                .eq_ignore_ascii_case("application/octet-stream")
        })
    {
        let filename = query
            .filename
            .ok_or_else(|| ServerError::bad_request("The uploaded file needs a filename."))?;
        let bytes = axum::body::to_bytes(request.into_body(), 50 * 1024 * 1024)
            .await
            .map_err(|error| ServerError::bad_request_error(&error))?;
        let bytes = UPLOAD_BUFFERS
            .run(move || bytes.to_vec())
            .await
            .map_err(|error| ServerError::internal_error(&error))?;
        json_http(
            state
                .service()
                .upload_session_file_bytes(session_id, filename, query.mime, bytes),
        )
        .await
    } else {
        use axum::extract::FromRequest;
        let Json(request) = Json::<WorkspaceFileUploadRequest>::from_request(request, &state)
            .await
            .map_err(|error| ServerError::bad_request_error(&error))?;
        json_http(state.service().upload_session_file(session_id, request)).await
    }
}

/// HTTP handler downloading a file from a workspace.
pub async fn download_workspace_file(
    State(state): State<AppState>,
    Path(workspace_id): Path<i64>,
    AxumQuery(query): AxumQuery<WorkspaceFileDownloadQuery>,
    headers: axum::http::HeaderMap,
    method: axum::http::Method,
) -> Result<axum::response::Response, ServerError> {
    let (filename, bytes) = state
        .service()
        .read_workspace_file(workspace_id, query)
        .await
        .map_err(server_error_from_application)?;
    Ok(super::attachment_response::attachment_response(
        &filename, bytes, false, &headers, &method,
    ))
}

#[derive(serde::Deserialize)]
/// Query parameters identifying a session media attachment to download.
pub struct SessionMediaQuery {
    path: String,
    #[serde(default)]
    download: bool,
}

/// HTTP handler downloading a session-scoped media attachment.
pub async fn download_session_media_file(
    crate::state::SessionScope(state): crate::state::SessionScope,
    Path(session_id): Path<i64>,
    AxumQuery(query): AxumQuery<SessionMediaQuery>,
    headers: axum::http::HeaderMap,
    method: axum::http::Method,
) -> Result<axum::response::Response, ServerError> {
    let (filename, bytes) = state
        .service()
        .read_session_media_file(session_id, WorkspaceFileDownloadQuery { path: query.path })
        .await
        .map_err(server_error_from_application)?;
    Ok(super::attachment_response::attachment_response(
        &filename,
        bytes,
        !query.download,
        &headers,
        &method,
    ))
}

use super::{
    AppState, AxumQuery, IntoResponse, Json, Path, ServerError, State, WorkspaceFileDownloadQuery,
    WorkspaceFileTreeQuery, WorkspaceFileUploadRequest, WorkspaceListQuery, WorkspacePathRequest,
    WorkspaceResolveRequest, json_http, json_http_found, server_error_from_application,
};
