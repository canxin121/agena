use agena_api::management::provider::{
    CredentialId, ProviderAuthCredentialResource, ProviderAuthCredentialsResponse,
    ProviderAuthFlowContinueRequest, ProviderAuthFlowResponse, ProviderAuthFlowStartRequest,
    ProviderAuthMethodsResponse,
};
use axum::http::StatusCode;

use super::{AppState, Json, Path, ServerError, State};

pub async fn list_provider_auth_methods(
    State(state): State<AppState>,
) -> Json<ProviderAuthMethodsResponse> {
    Json(state.list_provider_auth_methods())
}

pub async fn list_provider_auth_credentials(
    State(state): State<AppState>,
) -> Result<Json<ProviderAuthCredentialsResponse>, ServerError> {
    Ok(Json(state.list_provider_auth_credentials().await?))
}

pub async fn get_provider_auth_credential(
    State(state): State<AppState>,
    Path(credential_id): Path<String>,
) -> Result<Json<ProviderAuthCredentialResource>, ServerError> {
    let credential_id = parse_credential_id(&credential_id)?;
    Ok(Json(
        state.get_provider_auth_credential(&credential_id).await?,
    ))
}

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

pub async fn start_provider_auth_flow(
    State(state): State<AppState>,
    Json(request): Json<ProviderAuthFlowStartRequest>,
) -> Result<Json<ProviderAuthFlowResponse>, ServerError> {
    Ok(Json(state.start_provider_auth_flow(request).await?))
}

pub async fn continue_provider_auth_flow(
    State(state): State<AppState>,
    Path(flow_id): Path<String>,
    Json(request): Json<ProviderAuthFlowContinueRequest>,
) -> Result<Json<ProviderAuthFlowResponse>, ServerError> {
    Ok(Json(
        state.continue_provider_auth_flow(&flow_id, request).await?,
    ))
}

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
