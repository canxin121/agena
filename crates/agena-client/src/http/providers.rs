//! Provider authentication, provider studio, and model catalog endpoints.

use agena_api::resource::{
    SavedProviderAdapterModelsRequest,
    auth::{
        AwsProfileNamesResponse, CredentialId, ProviderAdapterModelsResponse,
        ProviderAuthCredentialResource, ProviderAuthCredentialsResponse,
        ProviderAuthFlowContinueRequest, ProviderAuthFlowResponse, ProviderAuthFlowStartRequest,
        ProviderAuthMethodsResponse, ProviderConfigDraft, ProviderModelsResponse,
        ProviderStudioCatalogTemplateRequest, ProviderStudioDeleteAdapterRequest,
        ProviderStudioDeleteModelRequest, ProviderStudioDeleteProviderRequest,
        ProviderStudioDraftModelsRequest, ProviderStudioModelDraftRequest,
        ProviderStudioModelDraftResponse, ProviderStudioSaveAdapterRequest,
        ProviderStudioSaveDraftRequest, ProviderStudioSaveModelRequest, ProviderStudioSaveResult,
        ProviderSummaryResource,
    },
};

use super::AgenaClient;
use crate::error::ClientError;

impl AgenaClient {
    /// Lists authentication methods supported by configured model providers.
    pub async fn list_provider_auth_methods(
        &self,
    ) -> Result<ProviderAuthMethodsResponse, ClientError> {
        self.get_json("/api/v1/provider-auth/methods").await
    }

    /// Lists stored authentication credentials across configured providers.
    pub async fn list_provider_auth_credentials(
        &self,
    ) -> Result<ProviderAuthCredentialsResponse, ClientError> {
        self.get_json("/api/v1/provider-auth/credentials").await
    }

    /// Fetches redacted metadata for a single provider authentication credential.
    pub async fn get_provider_auth_credential(
        &self,
        credential_id: &CredentialId,
    ) -> Result<ProviderAuthCredentialResource, ClientError> {
        let url = self.endpoint_with_id(
            "/api/v1/provider-auth/credentials",
            credential_id.as_ref(),
            "",
        )?;
        self.get_json_at(url).await
    }

    /// Deletes a stored provider authentication credential.
    pub async fn delete_provider_auth_credential(
        &self,
        credential_id: &CredentialId,
    ) -> Result<(), ClientError> {
        let url = self.endpoint_with_id(
            "/api/v1/provider-auth/credentials",
            credential_id.as_ref(),
            "",
        )?;
        self.delete_no_content(url).await
    }

    /// Refreshes a stored OAuth/renewable provider authentication credential.
    pub async fn refresh_provider_auth_credential(
        &self,
        credential_id: &CredentialId,
    ) -> Result<ProviderAuthCredentialResource, ClientError> {
        let url = self.endpoint_with_id(
            "/api/v1/provider-auth/credentials",
            credential_id.as_ref(),
            "/refresh",
        )?;
        let response = self
            .send_request(reqwest::Method::POST, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Starts an interactive authentication flow for a provider.
    pub async fn start_provider_auth_flow(
        &self,
        request: &ProviderAuthFlowStartRequest,
    ) -> Result<ProviderAuthFlowResponse, ClientError> {
        self.post_json("/api/v1/provider-auth/flows/start", request)
            .await
    }

    /// Advances an in-progress provider authentication flow with user input or callback data.
    pub async fn continue_provider_auth_flow(
        &self,
        flow_id: &str,
        request: &ProviderAuthFlowContinueRequest,
    ) -> Result<ProviderAuthFlowResponse, ClientError> {
        let url = self.endpoint_with_id("/api/v1/provider-auth/flows", flow_id, "/continue")?;
        self.post_json_at(url, request).await
    }

    /// Cancels an active provider authentication flow by `flow_id`.
    pub async fn cancel_provider_auth_flow(&self, flow_id: &str) -> Result<(), ClientError> {
        let url = self.endpoint_with_id("/api/v1/provider-auth/flows", flow_id, "")?;
        self.delete_no_content(url).await
    }

    /// Lists all configured model providers and their summary metadata.
    pub async fn list_providers(&self) -> Result<Vec<ProviderSummaryResource>, ClientError> {
        self.get_json("/api/v1/providers").await
    }

    /// Lists locally discovered AWS profile names available for Bedrock providers.
    pub async fn list_aws_profile_names(&self) -> Result<AwsProfileNamesResponse, ClientError> {
        self.get_json("/api/v1/providers/aws-profiles").await
    }

    /// Lists models available from a configured provider.
    pub async fn list_provider_models(
        &self,
        provider_id: &str,
    ) -> Result<ProviderModelsResponse, ClientError> {
        let url = self.endpoint_with_id("/api/v1/providers", provider_id, "/models")?;
        self.get_json_at(url).await
    }

    /// Lists models saved under a specific provider adapter configuration.
    pub async fn list_saved_provider_adapter_models(
        &self,
        provider_id: &str,
        request: &SavedProviderAdapterModelsRequest,
    ) -> Result<ProviderAdapterModelsResponse, ClientError> {
        let url = self.endpoint_with_id("/api/v1/providers", provider_id, "/models")?;
        self.post_json_at(url, request).await
    }

    /// Return configured models grouped by adapter, including each adapter's enabled state.
    pub async fn list_configured_provider_adapter_models(
        &self,
        provider_id: &str,
    ) -> Result<ProviderAdapterModelsResponse, ClientError> {
        let url = self.endpoint_with_id("/api/v1/providers", provider_id, "/configured-models")?;
        self.get_json_at(url).await
    }

    /// Loads the editable Provider Studio draft for a provider.
    pub async fn get_provider_studio_draft(
        &self,
        provider_id: Option<&str>,
    ) -> Result<ProviderConfigDraft, ClientError> {
        let mut url = self.endpoint("/api/v1/provider-studio/draft");
        if let Some(provider_id) = provider_id {
            url.query_pairs_mut()
                .append_pair("provider_id", provider_id);
        }
        self.get_json_at(url).await
    }

    /// Lists models visible within a Provider Studio draft configuration.
    pub async fn list_provider_studio_draft_models(
        &self,
        request: &ProviderStudioDraftModelsRequest,
    ) -> Result<ProviderAdapterModelsResponse, ClientError> {
        self.post_json("/api/v1/provider-studio/draft/models", request)
            .await
    }

    /// Loads the editable Provider Studio draft for a single model route.
    pub async fn get_provider_studio_model_draft(
        &self,
        request: &ProviderStudioModelDraftRequest,
    ) -> Result<ProviderStudioModelDraftResponse, ClientError> {
        self.post_json("/api/v1/provider-studio/draft/model", request)
            .await
    }

    /// Applies a catalog template entry to a Provider Studio model draft.
    pub async fn apply_provider_studio_catalog_template(
        &self,
        request: &ProviderStudioCatalogTemplateRequest,
    ) -> Result<ProviderStudioModelDraftResponse, ClientError> {
        self.post_json(
            "/api/v1/provider-studio/draft/model/catalog-template",
            request,
        )
        .await
    }

    /// Validates and saves a Provider Studio provider draft.
    pub async fn save_provider_studio_draft(
        &self,
        request: &ProviderStudioSaveDraftRequest,
    ) -> Result<ProviderStudioSaveResult, ClientError> {
        self.post_json("/api/v1/provider-studio/save", request)
            .await
    }

    /// Validates and saves a Provider Studio adapter draft.
    pub async fn save_provider_studio_adapter(
        &self,
        request: &ProviderStudioSaveAdapterRequest,
    ) -> Result<ProviderStudioSaveResult, ClientError> {
        self.post_json("/api/v1/provider-studio/save-adapter", request)
            .await
    }

    /// Validates and saves a Provider Studio model draft.
    pub async fn save_provider_studio_model(
        &self,
        request: &ProviderStudioSaveModelRequest,
    ) -> Result<ProviderStudioSaveResult, ClientError> {
        self.post_json("/api/v1/provider-studio/save-model", request)
            .await
    }

    /// Deletes a configured provider via Provider Studio.
    pub async fn delete_provider_studio_provider(
        &self,
        request: &ProviderStudioDeleteProviderRequest,
    ) -> Result<ProviderStudioSaveResult, ClientError> {
        self.post_json("/api/v1/provider-studio/delete-provider", request)
            .await
    }

    /// Deletes a configured provider adapter via Provider Studio.
    pub async fn delete_provider_studio_adapter(
        &self,
        request: &ProviderStudioDeleteAdapterRequest,
    ) -> Result<ProviderStudioSaveResult, ClientError> {
        self.post_json("/api/v1/provider-studio/delete-adapter", request)
            .await
    }

    /// Deletes a configured model route via Provider Studio.
    pub async fn delete_provider_studio_model(
        &self,
        request: &ProviderStudioDeleteModelRequest,
    ) -> Result<ProviderStudioSaveResult, ClientError> {
        self.post_json("/api/v1/provider-studio/delete-model", request)
            .await
    }

    /// List the resolved model catalog (optionally filtered by query and
    /// paginated) through `GET /api/v1/model-catalog`.
    pub async fn model_catalog(
        &self,
        query: &str,
        origin: Option<&str>,
        offset: usize,
        limit: usize,
    ) -> Result<agena_api::resource::ModelCatalogListResponse, ClientError> {
        let mut url = self.endpoint("/api/v1/model-catalog");
        {
            let mut params = url.query_pairs_mut();
            if !query.is_empty() {
                params.append_pair("q", query);
            }
            if let Some(origin) = origin.filter(|origin| !origin.is_empty()) {
                params.append_pair("origin", origin);
            }
            params.append_pair("offset", &offset.to_string());
            params.append_pair("limit", &limit.to_string());
        }
        let response = self
            .send_request(reqwest::Method::GET, url, None, None)
            .await?;
        self.parse_json(response).await
    }

    /// Resolve display-only catalog suggestions for raw provider model IDs.
    pub async fn model_catalog_matches(
        &self,
        model_ids: &[String],
    ) -> Result<agena_api::resource::ModelCatalogMatchResponse, ClientError> {
        self.post_json(
            "/api/v1/model-catalog/match",
            serde_json::json!({ "model_ids": model_ids }),
        )
        .await
    }

    /// Request the server to refresh its model catalog through
    /// `POST /api/v1/model-catalog/refresh`.
    pub async fn refresh_model_catalog(
        &self,
    ) -> Result<agena_api::resource::ModelCatalogRefreshResponse, ClientError> {
        self.post_json("/api/v1/model-catalog/refresh", serde_json::json!({}))
            .await
    }
}
