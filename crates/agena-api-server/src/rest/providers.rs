pub async fn list_providers(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        agena_application::provider_queries::list_providers_response(state.application()),
    ))
}

pub async fn refresh_provider_client_versions(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ServerError> {
    let versions = state
        .application()
        .refresh_provider_client_versions()
        .await
        .map_err(server_error_from_application)?;
    Ok(Json(serde_json::json!({
        "codex": versions.codex,
        "claude": versions.claude,
        "gemini": versions.gemini,
    })))
}

pub async fn list_aws_profile_names(
    State(state): State<AppState>,
) -> Result<impl IntoResponse, ServerError> {
    let profiles = state
        .application()
        .run_blocking(|_| agena_application::provider_queries::list_aws_profile_names())
        .await
        .map_err(ServerError::from)?;
    Ok(Json(agena_api::resource::AwsProfileNamesResponse {
        profiles,
    }))
}

pub async fn list_provider_models(
    State(state): State<AppState>,
    Path(provider_id): Path<String>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        agena_application::provider_queries::list_provider_models_response(
            state.application(),
            provider_id,
        )
        .await
        .map_err(server_error_from_application)?,
    ))
}

pub async fn list_configured_provider_models(
    State(state): State<AppState>,
    Path(provider_id): Path<String>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        agena_application::provider_queries::list_configured_provider_models_response(
            state.application(),
            provider_id,
        )
        .map_err(server_error_from_application)?,
    ))
}

pub async fn list_provider_adapter_models(
    State(state): State<AppState>,
    Json(request): Json<ListProviderAdapterModelsParams>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        agena_application::provider_queries::list_provider_adapter_models_response(
            state.application(),
            request,
        )
        .await
        .map_err(server_error_from_application)?,
    ))
}

pub async fn list_saved_provider_adapter_models(
    State(state): State<AppState>,
    Path(provider_id): Path<String>,
    Json(request): Json<SavedProviderAdapterModelsRequest>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        agena_application::provider_queries::list_saved_provider_adapter_models_response(
            state.application(),
            ListSavedProviderAdapterModelsParams {
                provider_id,
                adapter_ids: request.adapter_ids,
            },
        )
        .await
        .map_err(server_error_from_application)?,
    ))
}

pub async fn list_configured_provider_adapter_models(
    State(state): State<AppState>,
    Path(provider_id): Path<String>,
) -> Result<impl IntoResponse, ServerError> {
    Ok(Json(
        agena_application::provider_queries::configured_provider_adapter_models_response(
            state.application(),
            Some(provider_id.as_str()),
        ),
    ))
}

#[derive(Debug, Clone, serde::Deserialize, Default)]
pub struct ProviderStudioDraftQuery {
    #[serde(default)]
    pub provider_id: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct ProviderStudioDraftModelsRequest {
    pub draft: agena_application::provider_studio::ProviderConfigDraft,
    #[serde(default)]
    pub adapter_ids: Vec<String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct ProviderStudioModelDraftRequest {
    pub draft: agena_application::provider_studio::ProviderConfigDraft,
    pub adapter_id: String,
    pub model_id: String,
    #[serde(default)]
    pub provider_model: Option<agena_api::resource::ProviderModelResource>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct ProviderStudioCatalogTemplateRequest {
    /// Entry to point the route at. Ignored when `clear` is set.
    #[serde(default)]
    pub catalog_model_id: String,
    pub model_value: serde_json::Value,
    /// Remove the route's catalog match so it resolves automatically again.
    #[serde(default)]
    pub clear: bool,
    #[serde(default)]
    pub provider_id: Option<String>,
    #[serde(default)]
    pub model_id: Option<String>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct ProviderStudioSaveDraftRequest {
    pub draft: agena_application::provider_studio::ProviderConfigDraft,
    #[serde(default)]
    pub adapter_model_lists: Vec<agena_api::resource::ProviderAdapterModelsResource>,
    #[serde(default)]
    pub selected_adapter_ids: Vec<String>,
    #[serde(default)]
    pub selected_model_keys: std::collections::BTreeSet<String>,
    #[serde(default)]
    pub model_config_values: std::collections::BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct ProviderStudioSaveAdapterRequest {
    pub draft: agena_application::provider_studio::ProviderConfigDraft,
    pub adapter_models: agena_api::resource::ProviderAdapterModelsResource,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct ProviderStudioSaveModelRequest {
    pub draft: agena_application::provider_studio::ProviderConfigDraft,
    pub adapter_id: String,
    pub model_id: String,
    pub model_value: serde_json::Value,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct ProviderStudioDeleteProviderRequest {
    pub provider_id: String,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct ProviderStudioDeleteAdapterRequest {
    pub draft: agena_application::provider_studio::ProviderConfigDraft,
    pub adapter_id: String,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct ProviderStudioDeleteModelRequest {
    pub draft: agena_application::provider_studio::ProviderConfigDraft,
    pub adapter_id: String,
    pub model_id: String,
}

#[derive(Debug, Clone, serde::Deserialize)]
pub struct ProviderStudioAuthRequest {
    pub draft: agena_application::provider_studio::ProviderConfigDraft,
}

pub async fn get_provider_studio_draft(
    State(state): State<AppState>,
    AxumQuery(query): AxumQuery<ProviderStudioDraftQuery>,
) -> Result<impl IntoResponse, ServerError> {
    let draft = state
        .application()
        .provider_config_draft(query.provider_id.as_deref())
        .map_err(server_error_from_application)?;
    Ok(Json(draft))
}

pub async fn list_provider_studio_draft_models(
    State(state): State<AppState>,
    Json(request): Json<ProviderStudioDraftModelsRequest>,
) -> Result<impl IntoResponse, ServerError> {
    let response = state
        .application()
        .list_draft_provider_adapter_models(&request.draft, &request.adapter_ids)
        .await
        .map_err(server_error_from_application)?;
    Ok(Json(response))
}

pub async fn get_provider_studio_model_draft(
    State(state): State<AppState>,
    Json(request): Json<ProviderStudioModelDraftRequest>,
) -> Result<impl IntoResponse, ServerError> {
    let details = state
        .application()
        .run_blocking(move |app| {
            app.provider_model_draft_details(
                &request.draft,
                request.adapter_id.as_str(),
                request.model_id.as_str(),
                request.provider_model.as_ref(),
            )
        })
        .await
        .map_err(server_error_from_application)?
        .map_err(server_error_from_application)?;
    Ok(Json(serde_json::json!({
        "value": details.value,
        "catalog_defaults": details.catalog_defaults,
        "catalog_model_id": details.catalog_model_id,
    })))
}

pub async fn apply_provider_studio_catalog_template(
    State(state): State<AppState>,
    Json(request): Json<ProviderStudioCatalogTemplateRequest>,
) -> Result<impl IntoResponse, ServerError> {
    let details = state
        .application()
        .provider_model_catalog_template_details(
            request.catalog_model_id.trim(),
            request.model_value,
            request.clear,
            request.provider_id.as_deref(),
            request.model_id.as_deref(),
        )
        .map_err(server_error_from_application)?;
    Ok(Json(serde_json::json!({
        "value": details.value,
        "catalog_defaults": details.catalog_defaults,
        "catalog_model_id": details.catalog_model_id,
    })))
}

pub async fn save_provider_studio_draft(
    State(state): State<AppState>,
    Json(request): Json<ProviderStudioSaveDraftRequest>,
) -> Result<impl IntoResponse, ProviderStudioSaveRejection> {
    let result = state
        .application()
        .save_provider_draft(
            request.draft,
            &request.adapter_model_lists,
            &request.selected_adapter_ids,
            &request.selected_model_keys,
            &request.model_config_values,
        )
        .await
        .map_err(ProviderStudioSaveRejection)?;
    Ok(Json(result))
}

pub async fn save_provider_studio_adapter(
    State(state): State<AppState>,
    Json(request): Json<ProviderStudioSaveAdapterRequest>,
) -> Result<impl IntoResponse, ProviderStudioSaveRejection> {
    let result = state
        .application()
        .save_provider_adapter_matches(request.draft, request.adapter_models)
        .await
        .map_err(ProviderStudioSaveRejection)?;
    Ok(Json(result))
}

pub async fn save_provider_studio_model(
    State(state): State<AppState>,
    Json(request): Json<ProviderStudioSaveModelRequest>,
) -> Result<impl IntoResponse, ProviderStudioSaveRejection> {
    let result = state
        .application()
        .save_provider_model_value(
            request.draft,
            request.adapter_id.as_str(),
            request.model_id.as_str(),
            request.model_value,
        )
        .await
        .map_err(ProviderStudioSaveRejection)?;
    Ok(Json(result))
}

pub async fn delete_provider_studio_provider(
    State(state): State<AppState>,
    Json(request): Json<ProviderStudioDeleteProviderRequest>,
) -> Result<impl IntoResponse, ProviderStudioSaveRejection> {
    let result = state
        .application()
        .delete_provider(request.provider_id.as_str())
        .await
        .map_err(ProviderStudioSaveRejection)?;
    Ok(Json(result))
}

pub async fn delete_provider_studio_adapter(
    State(state): State<AppState>,
    Json(request): Json<ProviderStudioDeleteAdapterRequest>,
) -> Result<impl IntoResponse, ProviderStudioSaveRejection> {
    let result = state
        .application()
        .delete_provider_adapter(request.draft, request.adapter_id.as_str())
        .await
        .map_err(ProviderStudioSaveRejection)?;
    Ok(Json(result))
}

pub async fn delete_provider_studio_model(
    State(state): State<AppState>,
    Json(request): Json<ProviderStudioDeleteModelRequest>,
) -> Result<impl IntoResponse, ProviderStudioSaveRejection> {
    let result = state
        .application()
        .delete_provider_model(
            request.draft,
            request.adapter_id.as_str(),
            request.model_id.as_str(),
        )
        .await
        .map_err(ProviderStudioSaveRejection)?;
    Ok(Json(result))
}

pub async fn start_provider_studio_auth(
    State(state): State<AppState>,
    Json(request): Json<ProviderStudioAuthRequest>,
) -> Result<impl IntoResponse, ServerError> {
    let result = state
        .application()
        .start_provider_draft_auth(request.draft)
        .await
        .map_err(provider_studio_auth_error)?;
    Ok(Json(result))
}

pub async fn continue_provider_studio_auth(
    State(state): State<AppState>,
    Json(request): Json<ProviderStudioAuthRequest>,
) -> Result<impl IntoResponse, ServerError> {
    let result = state
        .application()
        .continue_provider_draft_auth(request.draft)
        .await
        .map_err(provider_studio_auth_error)?;
    Ok(Json(result))
}

pub struct ProviderStudioSaveRejection(agena_application::provider_studio::ProviderStudioSaveError);

impl IntoResponse for ProviderStudioSaveRejection {
    fn into_response(self) -> axum::response::Response {
        use agena_api::management::provider::ProviderStudioSaveValidationResponse;
        use agena_application::provider_studio::ProviderStudioSaveError;

        let validation = match &self.0 {
            ProviderStudioSaveError::Validation(error) => Some(error.problem()),
            _ => None,
        };
        let error = server_error_from_application(self.0.into());
        if let Some(validation) = validation {
            let status = error.status();
            let problem = error.into_api().problem;
            (
                status,
                Json(ProviderStudioSaveValidationResponse {
                    problem,
                    validation,
                }),
            )
                .into_response()
        } else {
            error.into_response()
        }
    }
}

fn provider_studio_auth_error(
    error: agena_application::provider_studio::ProviderDraftAuthError,
) -> ServerError {
    agena_application::ApplicationError::from(error).into()
}

use super::{
    AppState, AxumQuery, IntoResponse, Json, ListProviderAdapterModelsParams,
    ListSavedProviderAdapterModelsParams, Path, SavedProviderAdapterModelsRequest, ServerError,
    State, server_error_from_application,
};
