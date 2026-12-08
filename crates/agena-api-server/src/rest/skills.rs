use agena_api::skills::{
    McpSkillConsentRequest, SkillCreateRequest, SkillEnabledRequest, SkillInstallRequest,
    SkillResourceWriteRequest, SkillUpdateRequest, SkillValidationRequest,
};

use super::*;

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
/// Query parameters identifying the target workspace for skill operations.
pub struct SkillWorkspaceQuery {
    pub workspace_id: Option<i64>,
}

#[derive(Debug, Deserialize, Default)]
#[serde(deny_unknown_fields)]
/// Query parameters selecting workspace or session scope for skill catalog reads.
pub struct SkillCatalogQuery {
    pub workspace_id: Option<i64>,
    pub session_id: Option<i64>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
/// Query parameters carrying an optimistic revision token for skill mutations.
pub struct SkillRevisionQuery {
    pub workspace_id: Option<i64>,
    pub expected_revision: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
/// Query parameters identifying a companion resource path within a skill.
pub struct SkillResourceQuery {
    pub workspace_id: Option<i64>,
    pub path: String,
    pub expected_revision: Option<String>,
}

/// HTTP handler listing the skill catalog for a workspace or session.
pub async fn list_skills(
    State(state): State<AppState>,
    AxumQuery(query): AxumQuery<SkillCatalogQuery>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(async {
        match query.session_id {
            Some(id) => state.application().list_skills_for_session(id).await,
            None => state.application().list_skills(query.workspace_id).await,
        }
    })
    .await
}

/// HTTP handler fetching full metadata and body for a single skill.
pub async fn get_skill(
    State(state): State<AppState>,
    AxumQuery(query): AxumQuery<SkillWorkspaceQuery>,
    Path(id): Path<String>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().get_skill(query.workspace_id, id)).await
}

/// HTTP handler creating a new managed skill.
pub async fn create_skill(
    State(state): State<AppState>,
    AxumQuery(query): AxumQuery<SkillWorkspaceQuery>,
    Json(request): Json<SkillCreateRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(
        state
            .application()
            .create_skill(query.workspace_id, request),
    )
    .await
}

/// HTTP handler updating an existing managed skill.
pub async fn update_skill(
    State(state): State<AppState>,
    AxumQuery(query): AxumQuery<SkillWorkspaceQuery>,
    Path(id): Path<String>,
    Json(request): Json<SkillUpdateRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(
        state
            .application()
            .update_skill(query.workspace_id, id, request),
    )
    .await
}

/// HTTP handler deleting a managed skill.
pub async fn delete_skill(
    State(state): State<AppState>,
    Path(id): Path<String>,
    AxumQuery(query): AxumQuery<SkillRevisionQuery>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(
        state
            .application()
            .delete_skill(query.workspace_id, id, query.expected_revision),
    )
    .await
}

/// HTTP handler enabling or disabling a skill.
pub async fn set_skill_enabled(
    State(state): State<AppState>,
    AxumQuery(query): AxumQuery<SkillWorkspaceQuery>,
    Path(id): Path<String>,
    Json(request): Json<SkillEnabledRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(
        state
            .application()
            .set_skill_enabled(query.workspace_id, id, request),
    )
    .await
}

/// HTTP handler reading a companion resource file from a skill.
pub async fn get_skill_resource(
    State(state): State<AppState>,
    Path(id): Path<String>,
    AxumQuery(query): AxumQuery<SkillResourceQuery>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(
        state
            .application()
            .get_skill_resource(query.workspace_id, id, query.path),
    )
    .await
}

/// HTTP handler writing a companion resource file into a skill.
pub async fn write_skill_resource(
    State(state): State<AppState>,
    AxumQuery(query): AxumQuery<SkillWorkspaceQuery>,
    Path(id): Path<String>,
    Json(request): Json<SkillResourceWriteRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(
        state
            .application()
            .write_skill_resource(query.workspace_id, id, request),
    )
    .await
}

/// HTTP handler deleting a companion resource file from a skill.
pub async fn delete_skill_resource(
    State(state): State<AppState>,
    Path(id): Path<String>,
    AxumQuery(query): AxumQuery<SkillResourceQuery>,
) -> Result<impl IntoResponse, ServerError> {
    let revision = query.expected_revision.ok_or_else(|| {
        ServerError::bad_request(
            "A package or resource revision is required. Refresh before deleting.",
        )
    })?;
    json_http(state.application().delete_skill_resource(
        query.workspace_id,
        id,
        query.path,
        revision,
    ))
    .await
}

/// HTTP handler validating a skill definition without persisting it.
pub async fn validate_skill(
    State(state): State<AppState>,
    AxumQuery(query): AxumQuery<SkillWorkspaceQuery>,
    Json(request): Json<SkillValidationRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(
        state
            .application()
            .validate_skill(query.workspace_id, request),
    )
    .await
}

/// HTTP handler previewing skills discovered from an external installation source.
pub async fn preview_skill_install(
    State(state): State<AppState>,
    AxumQuery(query): AxumQuery<SkillWorkspaceQuery>,
    Json(request): Json<SkillInstallRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(
        state
            .application()
            .preview_skill_install(query.workspace_id, request),
    )
    .await
}

/// HTTP handler installing one or more skills from an external source.
pub async fn install_skills(
    State(state): State<AppState>,
    AxumQuery(query): AxumQuery<SkillWorkspaceQuery>,
    Json(request): Json<SkillInstallRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(
        state
            .application()
            .install_skills(query.workspace_id, request),
    )
    .await
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
/// Query parameters identifying an MCP skill consent entry to revoke.
pub struct McpSkillConsentRevokeQuery {
    pub workspace_id: Option<i64>,
    pub server: String,
    pub uri: String,
}

/// HTTP handler listing recorded MCP skill consent decisions.
pub async fn list_mcp_skill_consents(
    State(state): State<AppState>,
    AxumQuery(_query): AxumQuery<SkillWorkspaceQuery>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().list_mcp_skill_consents()).await
}

/// HTTP handler approving a versioned MCP skill consent entry.
pub async fn approve_mcp_skill_consent(
    State(state): State<AppState>,
    AxumQuery(_query): AxumQuery<SkillWorkspaceQuery>,
    Json(request): Json<McpSkillConsentRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.application().approve_mcp_skill_consent(request)).await
}

/// HTTP handler revoking an approved MCP skill consent entry.
pub async fn revoke_mcp_skill_consent(
    State(state): State<AppState>,
    AxumQuery(query): AxumQuery<McpSkillConsentRevokeQuery>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(
        state
            .application()
            .revoke_mcp_skill_consent(query.server, query.uri),
    )
    .await
}
