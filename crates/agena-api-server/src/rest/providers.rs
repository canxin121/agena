use agena_api::{
    management::provider::{
        ProviderConfigDraft, ProviderStudioCatalogTemplateRequest,
        ProviderStudioDeleteAdapterRequest, ProviderStudioDeleteModelRequest,
        ProviderStudioDeleteProviderRequest, ProviderStudioDraftModelsRequest,
        ProviderStudioModelDraftRequest, ProviderStudioModelDraftResponse,
        ProviderStudioSaveAdapterRequest, ProviderStudioSaveDraftRequest,
        ProviderStudioSaveModelRequest, ProviderStudioSaveResult,
    },
    queries::ListSavedProviderAdapterModelsParams,
    resource::{
        AwsProfileNamesResponse, ProviderAdapterModelsResponse, ProviderModelsResponse,
        ProviderSummaryResource, SavedProviderAdapterModelsRequest,
    },
};
use serde_json::Value;

use super::{AppState, AxumQuery, Deserialize, Json, Path, ServerError, State};

pub async fn list_providers(State(state): State<AppState>) -> Json<Vec<ProviderSummaryResource>> {
    Json(state.list_providers())
}

pub async fn list_aws_profile_names(
    State(state): State<AppState>,
) -> Result<Json<AwsProfileNamesResponse>, ServerError> {
    Ok(Json(state.list_aws_profile_names().await?))
}

pub async fn list_provider_models(
    State(state): State<AppState>,
    Path(provider_id): Path<String>,
) -> Result<Json<ProviderModelsResponse>, ServerError> {
    Ok(Json(state.list_provider_models(provider_id).await?))
}

pub async fn list_saved_provider_adapter_models(
    State(state): State<AppState>,
    Path(provider_id): Path<String>,
    Json(request): Json<SavedProviderAdapterModelsRequest>,
) -> Result<Json<ProviderAdapterModelsResponse>, ServerError> {
    let params = ListSavedProviderAdapterModelsParams {
        provider_id,
        adapter_ids: request.adapter_ids,
    };
    Ok(Json(
        state.list_saved_provider_adapter_models(params).await?,
    ))
}

pub async fn list_configured_provider_adapter_models(
    State(state): State<AppState>,
    Path(provider_id): Path<String>,
) -> Json<ProviderAdapterModelsResponse> {
    Json(state.list_configured_provider_adapter_models(&provider_id))
}

#[derive(Debug, Clone, Deserialize, Default)]
pub struct ProviderStudioDraftQuery {
    pub provider_id: Option<String>,
}

pub async fn get_provider_studio_draft(
    State(state): State<AppState>,
    AxumQuery(query): AxumQuery<ProviderStudioDraftQuery>,
) -> Result<Json<ProviderConfigDraft>, ServerError> {
    let draft = state
        .run_blocking(move |app| app.get_provider_studio_draft(query.provider_id.as_deref()))
        .await??;
    Ok(Json(draft))
}

pub async fn list_provider_studio_draft_models(
    State(state): State<AppState>,
    Json(request): Json<ProviderStudioDraftModelsRequest>,
) -> Result<Json<ProviderAdapterModelsResponse>, ServerError> {
    Ok(Json(
        state.list_provider_studio_draft_models(request).await?,
    ))
}

pub async fn get_provider_studio_model_draft(
    State(state): State<AppState>,
    Json(request): Json<ProviderStudioModelDraftRequest>,
) -> Result<Json<ProviderStudioModelDraftResponse>, ServerError> {
    Ok(Json(state.get_provider_studio_model_draft(request).await?))
}

#[derive(Deserialize)]
#[serde(try_from = "Value")]
pub struct CatalogTemplateBody(ProviderStudioCatalogTemplateRequest);

impl TryFrom<Value> for CatalogTemplateBody {
    type Error = serde_json::Error;

    fn try_from(mut body: Value) -> Result<Self, Self::Error> {
        // The Web editor omits the catalog ID when clearing a selection.
        if let Some(fields) = body.as_object_mut()
            && fields.get("clear").and_then(Value::as_bool) == Some(true)
        {
            fields
                .entry("catalog_model_id")
                .or_insert_with(|| Value::String(String::new()));
        }
        serde_json::from_value(body).map(Self)
    }
}

pub async fn apply_provider_studio_catalog_template(
    State(state): State<AppState>,
    Json(CatalogTemplateBody(request)): Json<CatalogTemplateBody>,
) -> Result<Json<ProviderStudioModelDraftResponse>, ServerError> {
    Ok(Json(state.apply_provider_studio_catalog_template(request)?))
}

pub async fn save_provider_studio_draft(
    State(state): State<AppState>,
    Json(request): Json<ProviderStudioSaveDraftRequest>,
) -> Result<Json<ProviderStudioSaveResult>, ServerError> {
    Ok(Json(state.save_provider_studio_draft(request).await?))
}

pub async fn save_provider_studio_adapter(
    State(state): State<AppState>,
    Json(request): Json<ProviderStudioSaveAdapterRequest>,
) -> Result<Json<ProviderStudioSaveResult>, ServerError> {
    Ok(Json(state.save_provider_studio_adapter(request).await?))
}

pub async fn save_provider_studio_model(
    State(state): State<AppState>,
    Json(request): Json<ProviderStudioSaveModelRequest>,
) -> Result<Json<ProviderStudioSaveResult>, ServerError> {
    Ok(Json(state.save_provider_studio_model(request).await?))
}

pub async fn delete_provider_studio_provider(
    State(state): State<AppState>,
    Json(request): Json<ProviderStudioDeleteProviderRequest>,
) -> Result<Json<ProviderStudioSaveResult>, ServerError> {
    Ok(Json(state.delete_provider_studio_provider(request).await?))
}

pub async fn delete_provider_studio_adapter(
    State(state): State<AppState>,
    Json(request): Json<ProviderStudioDeleteAdapterRequest>,
) -> Result<Json<ProviderStudioSaveResult>, ServerError> {
    Ok(Json(state.delete_provider_studio_adapter(request).await?))
}

pub async fn delete_provider_studio_model(
    State(state): State<AppState>,
    Json(request): Json<ProviderStudioDeleteModelRequest>,
) -> Result<Json<ProviderStudioSaveResult>, ServerError> {
    Ok(Json(state.delete_provider_studio_model(request).await?))
}
