use agena_api::management::provider::{
    CredentialId, ProviderAuthCredentialResource, ProviderAuthCredentialsResponse,
    ProviderAuthFlowContinueRequest, ProviderAuthFlowResponse, ProviderAuthFlowStartRequest,
    ProviderAuthMethodsResponse,
};
use axum::http::StatusCode;

use super::{AppState, Json, Path, ServerError, State};

/// HTTP handler listing supported provider authentication methods.
pub async fn list_provider_auth_methods(
    State(state): State<AppState>,
) -> Json<ProviderAuthMethodsResponse> {
    Json(state.list_provider_auth_methods())
}

/// HTTP handler listing stored provider authentication credentials.
pub async fn list_provider_auth_credentials(
    State(state): State<AppState>,
) -> Result<Json<ProviderAuthCredentialsResponse>, ServerError> {
    Ok(Json(state.list_provider_auth_credentials().await?))
}

/// HTTP handler fetching redacted metadata for one provider credential.
pub async fn get_provider_auth_credential(
    State(state): State<AppState>,
    Path(credential_id): Path<String>,
) -> Result<Json<ProviderAuthCredentialResource>, ServerError> {
    let credential_id = parse_credential_id(&credential_id)?;
    Ok(Json(
        state.get_provider_auth_credential(&credential_id).await?,
    ))
}

/// HTTP handler deleting a stored provider authentication credential.
pub async fn delete_provider_auth_credential(
    State(state): State<AppState>,
    Path(credential_id): Path<String>,
) -> Result<StatusCode, ServerError> {
    let credential_id = parse_credential_id(&credential_id)?;
    if state
        .delete_provider_auth_credential(&credential_id)
        .await?
    {
        Ok(StatusCode::NO_CONTENT)
    } else {
        Err(ServerError::not_found(
            "The provider credential was not found.",
        ))
    }
}

/// HTTP handler refreshing a renewable provider authentication credential.
pub async fn refresh_provider_auth_credential(
    State(state): State<AppState>,
    Path(credential_id): Path<String>,
) -> Result<Json<ProviderAuthCredentialResource>, ServerError> {
    let credential_id = parse_credential_id(&credential_id)?;
    Ok(Json(
        state
            .refresh_provider_auth_credential(&credential_id)
            .await?,
    ))
}

/// HTTP handler starting an interactive provider authentication flow.
pub async fn start_provider_auth_flow(
    State(state): State<AppState>,
    Json(request): Json<ProviderAuthFlowStartRequest>,
) -> Result<Json<ProviderAuthFlowResponse>, ServerError> {
    Ok(Json(state.start_provider_auth_flow(request).await?))
}

/// HTTP handler advancing an active provider authentication flow.
pub async fn continue_provider_auth_flow(
    State(state): State<AppState>,
    Path(flow_id): Path<String>,
    Json(request): Json<ProviderAuthFlowContinueRequest>,
) -> Result<Json<ProviderAuthFlowResponse>, ServerError> {
    Ok(Json(
        state.continue_provider_auth_flow(&flow_id, request).await?,
    ))
}

/// HTTP handler cancelling an active provider authentication flow.
pub async fn cancel_provider_auth_flow(
    State(state): State<AppState>,
    Path(flow_id): Path<String>,
) -> Result<StatusCode, ServerError> {
    state.cancel_provider_auth_flow(&flow_id).await?;
    Ok(StatusCode::NO_CONTENT)
}

fn parse_credential_id(value: &str) -> Result<CredentialId, ServerError> {
    value
        .parse()
        .map_err(|_| ServerError::bad_request("The provider credential ID is invalid."))
}
