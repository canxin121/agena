#[derive(serde::Deserialize)]
/// Query parameters targeting workspace or global scope when listing permission rules.
pub struct PermissionRulesListTarget {
    workspace_id: Option<i64>,
}

/// HTTP handler listing permission rules in the requested scope.
pub async fn list_permission_rules(
    State(state): State<AppState>,
    AxumQuery(query): AxumQuery<SearchPaginationQuery>,
    AxumQuery(target): AxumQuery<PermissionRulesListTarget>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(
        state
            .service()
            .list_permission_rules_for_workspace(query, target.workspace_id),
    )
    .await
}

/// HTTP handler applying a batch of permission rule mutations.
pub async fn batch_permission_rules(
    State(state): State<AppState>,
    Json(request): Json<PermissionRuleBatchRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.service().batch_permission_rules(request)).await
}

/// HTTP handler fetching a single permission rule by identifier.
pub async fn get_permission_rule(
    State(state): State<AppState>,
    Path(rule_id): Path<i64>,
) -> Result<impl IntoResponse, ServerError> {
    json_http_found(state.service().get_permission_rule(rule_id), || {
        format!("permission rule not found: {rule_id}")
    })
    .await
}

/// HTTP handler creating a new permission rule.
pub async fn create_permission_rule(
    State(state): State<AppState>,
    Json(request): Json<UpsertPermissionRuleParams>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.service().create_permission_rule(request)).await
}

/// HTTP handler replacing an existing permission rule by identifier.
pub async fn replace_permission_rule(
    State(state): State<AppState>,
    Path(rule_id): Path<i64>,
    Json(request): Json<UpsertPermissionRuleParams>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.service().replace_permission_rule(rule_id, request)).await
}

/// HTTP handler revoking an active permission rule.
pub async fn revoke_permission_rule(
    State(state): State<AppState>,
    Path(rule_id): Path<i64>,
    Json(request): Json<PermissionRuleRevokeRequest>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(
        state
            .service()
            .revoke_permission_rule(rule_id, request.reason),
    )
    .await
}

/// HTTP handler deleting a permission rule by identifier.
pub async fn delete_permission_rule(
    State(state): State<AppState>,
    Path(rule_id): Path<i64>,
) -> Result<impl IntoResponse, ServerError> {
    json_http(state.service().delete_permission_rule(rule_id)).await
}
use super::{
    AppState, AxumQuery, IntoResponse, Json, Path, PermissionRuleBatchRequest,
    PermissionRuleRevokeRequest, SearchPaginationQuery, ServerError, State,
    UpsertPermissionRuleParams, json_http, json_http_found,
};
