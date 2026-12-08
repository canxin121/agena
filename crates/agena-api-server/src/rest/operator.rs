#[derive(Debug, Clone, serde::Deserialize)]
/// JSON request body for invoking a tool inside a session context.
pub struct SessionToolInvokeRequest {
    pub tool: String,
    #[serde(default)]
    pub input: Option<serde_json::Value>,
}

/// HTTP handler listing available operator-level tools.
pub async fn list_operator_tools(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(state.application().list_operator_tools().await))
}

/// HTTP handler invoking an operator-level tool.
pub async fn invoke_operator_tool(
    State(state): State<AppState>,
    Json(request): Json<OperatorToolInvokeRequest>,
) -> Result<impl IntoResponse, ServerError> {
    if request.use_mcp_policy {
        return json_http(state.application().execute_operator_tool_with_mcp_policy(
            request.workspace_id,
            request.tool.as_str(),
            request.input,
        ))
        .await;
    }
    if request.unrestricted_permissions {
        return json_http(state.application().execute_operator_tool_unrestricted(
            request.workspace_id,
            request.tool.as_str(),
            request.input,
        ))
        .await;
    }
    json_http(state.application().execute_operator_tool_with_sandbox(
        request.workspace_id,
        request.tool.as_str(),
        request.input,
        request.sandbox_enabled,
    ))
    .await
}

/// HTTP handler listing tools available inside a session.
pub async fn list_session_tools(
    State(state): State<AppState>,
    Path(session_id): Path<i64>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().session_tool_catalog(session_id)).await
}

/// HTTP handler invoking a tool inside a session context.
pub async fn invoke_session_tool(
    State(state): State<AppState>,
    Path(session_id): Path<i64>,
    Json(request): Json<SessionToolInvokeRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().invoke_session_cli_tool(
        session_id,
        request.tool.as_str(),
        request.input,
    ))
    .await
}

use super::{
    AppState, IntoResponse, Json, OperatorToolInvokeRequest, Path, ServerError, State, json_http,
};
