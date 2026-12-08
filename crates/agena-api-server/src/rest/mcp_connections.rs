//! Authenticated management of Agena's connections to external MCP services.
use super::*;
use agena_api::mcp_connections::*;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
/// Query parameters carrying an optimistic configuration revision for MCP mutations.
pub struct McpRevisionQuery {
    pub expected_revision: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
/// Query parameters selecting capability kind and pagination cursor for an MCP connection.
pub struct McpCapabilitiesQuery {
    pub kind: String,
    pub cursor: Option<String>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
/// Query parameters identifying an OAuth flow or credential scope for an MCP connection.
pub struct McpAuthQuery {
    pub flow_id: Option<String>,
}

/// HTTP handler listing configured MCP connections and their live runtime statuses.
pub async fn list_mcp_connections(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().mcp_connections()).await
}
/// HTTP handler fetching detailed configuration, capabilities, and OAuth health for one MCP connection.
pub async fn get_mcp_connection(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().mcp_connection(id)).await
}
/// HTTP handler creating a new MCP connection configuration.
pub async fn create_mcp_connection(
    State(state): State<AppState>,
    Json(request): Json<McpConnectionCreateRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().create_mcp_connection(request)).await
}
/// HTTP handler updating an existing MCP connection configuration.
pub async fn update_mcp_connection(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<McpConnectionUpdateRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().update_mcp_connection(id, request)).await
}
/// HTTP handler deleting an MCP connection configuration.
pub async fn delete_mcp_connection(
    State(state): State<AppState>,
    Path(id): Path<String>,
    AxumQuery(query): AxumQuery<McpRevisionQuery>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(
        state
            .application()
            .remove_mcp_connection(id, query.expected_revision),
    )
    .await
}
/// HTTP handler enabling or disabling a single MCP connection.
pub async fn set_mcp_connection_enabled(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<McpConnectionEnabledRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().set_mcp_connection_enabled(id, request)).await
}
/// HTTP handler enabling or disabling the global MCP bridge.
pub async fn set_mcp_bridge_enabled(
    State(state): State<AppState>,
    Json(request): Json<McpBridgeEnabledRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().set_mcp_bridge_enabled(request)).await
}
/// HTTP handler previewing MCP connection definitions parsed from an import payload.
pub async fn preview_mcp_import(
    State(state): State<AppState>,
    Json(request): Json<McpImportPreviewRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().preview_mcp_import(request)).await
}
/// HTTP handler importing one or more MCP connection definitions.
pub async fn import_mcp_connections(
    State(state): State<AppState>,
    Json(request): Json<McpImportRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().import_mcp_connections(request)).await
}
/// HTTP handler triggering an immediate reconnect for an MCP connection.
pub async fn reconnect_mcp_connection(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().reconnect_mcp_connection(id)).await
}
/// HTTP handler probing an MCP connection in isolation and returning diagnostic results.
pub async fn test_mcp_connection(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().test_mcp_connection(id)).await
}
/// HTTP handler listing paginated tools, resources, templates, or prompts for an MCP connection.
pub async fn mcp_connection_capabilities(
    State(state): State<AppState>,
    Path(id): Path<String>,
    AxumQuery(query): AxumQuery<McpCapabilitiesQuery>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(
        state
            .application()
            .mcp_connection_capabilities(id, query.kind, query.cursor),
    )
    .await
}
/// HTTP handler reading a resource by URI from a connected MCP server.
pub async fn read_mcp_connection_resource(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<McpResourceReadRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(
        state
            .application()
            .read_mcp_connection_resource(id, request),
    )
    .await
}
/// HTTP handler rendering a prompt from a connected MCP server.
pub async fn get_mcp_connection_prompt(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<McpPromptGetRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().get_mcp_connection_prompt(id, request)).await
}
/// HTTP handler storing a manual bearer credential for an MCP connection.
pub async fn set_mcp_connection_credential(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<McpCredentialRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(
        state
            .application()
            .set_mcp_connection_credential(id, Some(request.token)),
    )
    .await
}
/// HTTP handler deleting stored credentials for an MCP connection.
pub async fn clear_mcp_connection_credential(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().set_mcp_connection_credential(id, None)).await
}
/// HTTP handler starting a browser PKCE OAuth flow for an MCP connection.
pub async fn start_mcp_connection_auth(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<McpOAuthStartRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().start_mcp_connection_auth(id, request)).await
}
/// HTTP handler completing a pending browser PKCE OAuth flow for an MCP connection.
pub async fn complete_mcp_connection_auth(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<McpOAuthCompleteRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(
        state
            .application()
            .complete_mcp_connection_auth(id, request),
    )
    .await
}
/// HTTP handler starting an OAuth 2.0 device-code authorization flow for an MCP connection.
pub async fn start_mcp_connection_device_auth(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().start_mcp_connection_device_auth(id)).await
}
/// HTTP handler polling an active OAuth 2.0 device-code authorization flow.
pub async fn poll_mcp_connection_device_auth(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Json(request): Json<McpOAuthDevicePollRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(
        state
            .application()
            .poll_mcp_connection_device_auth(id, request),
    )
    .await
}
/// HTTP handler cancelling pending OAuth flows and clearing credentials for an MCP connection.
pub async fn clear_mcp_connection_auth(
    State(state): State<AppState>,
    Path(id): Path<String>,
    AxumQuery(query): AxumQuery<McpAuthQuery>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(
        state
            .application()
            .clear_mcp_connection_auth(id, query.flow_id),
    )
    .await
}
/// HTTP handler listing persisted async MCP tasks.
pub async fn list_mcp_tasks(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().mcp_tasks()).await
}
/// HTTP handler resuming a persisted async MCP task.
pub async fn resume_mcp_task(
    State(state): State<AppState>,
    Path(local_id): Path<String>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().resume_mcp_task(local_id)).await
}
/// HTTP handler cancelling a persisted async MCP task.
pub async fn cancel_mcp_task(
    State(state): State<AppState>,
    Path(local_id): Path<String>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().cancel_mcp_task(local_id)).await
}
