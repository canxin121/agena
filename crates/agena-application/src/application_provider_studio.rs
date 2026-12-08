//! Shared Provider Studio entry points for transport and embedded callers.

use agena_api::management::provider::{
    ProviderConfigDraft, ProviderStudioCatalogTemplateRequest, ProviderStudioDeleteAdapterRequest,
    ProviderStudioDeleteModelRequest, ProviderStudioDeleteProviderRequest,
    ProviderStudioModelDraftRequest, ProviderStudioModelDraftResponse,
    ProviderStudioSaveAdapterRequest, ProviderStudioSaveDraftRequest,
    ProviderStudioSaveModelRequest, ProviderStudioSaveResult,
};
use agena_domain::ProviderId;

use crate::{
    Application, ApplicationError,
    provider_studio::{ProviderStudioSaveError, save},
};

impl Application {
    /// Loads the editable Provider Studio draft for a provider.
    pub fn get_provider_studio_draft(
        &self,
        provider_id: Option<&str>,
    ) -> Result<ProviderConfigDraft, ApplicationError> {
        let Some(provider_id) = provider_id.map(str::trim).filter(|id| !id.is_empty()) else {
            return Ok(ProviderConfigDraft::new_empty());
        };
        let provider = self
            .provider_catalog()
            .configured_editor(&ProviderId::new(provider_id))
            .ok_or_else(|| {
                ApplicationError::not_found_with_diagnostic(
                    "The provider was not found.",
                    format_args!("provider {provider_id} not found"),
                )
            })?;
        Ok(ProviderConfigDraft::from_configured_editor(provider))
    }

    /// Validates and persists a Provider Studio provider draft.
    pub async fn save_provider_studio_draft(
        &self,
        req: ProviderStudioSaveDraftRequest,
    ) -> Result<ProviderStudioSaveResult, ProviderStudioSaveError> {
        save::save_provider_draft(self, req).await
    }

    /// Validates and persists a Provider Studio adapter draft.
    pub async fn save_provider_studio_adapter(
        &self,
        req: ProviderStudioSaveAdapterRequest,
    ) -> Result<ProviderStudioSaveResult, ProviderStudioSaveError> {
        save::save_provider_adapter(self, req).await
    }

    /// Validates and persists a Provider Studio model route draft.
    pub async fn save_provider_studio_model(
        &self,
        req: ProviderStudioSaveModelRequest,
    ) -> Result<ProviderStudioSaveResult, ProviderStudioSaveError> {
        save::save_provider_model(self, req).await
    }

    /// Deletes a configured provider via Provider Studio.
    pub async fn delete_provider_studio_provider(
        &self,
        req: ProviderStudioDeleteProviderRequest,
    ) -> Result<ProviderStudioSaveResult, ProviderStudioSaveError> {
        save::delete_provider(self, req).await
    }

    /// Deletes a configured provider adapter via Provider Studio.
    pub async fn delete_provider_studio_adapter(
        &self,
        req: ProviderStudioDeleteAdapterRequest,
    ) -> Result<ProviderStudioSaveResult, ProviderStudioSaveError> {
        save::delete_provider_adapter(self, req).await
    }

    /// Deletes a configured model route via Provider Studio.
    pub async fn delete_provider_studio_model(
        &self,
        req: ProviderStudioDeleteModelRequest,
    ) -> Result<ProviderStudioSaveResult, ProviderStudioSaveError> {
        save::delete_provider_model(self, req).await
    }

    /// Loads the editable Provider Studio draft for a single model route.
    pub async fn get_provider_studio_model_draft(
        &self,
        req: ProviderStudioModelDraftRequest,
    ) -> Result<ProviderStudioModelDraftResponse, ApplicationError> {
        self.run_blocking(move |app| save::provider_model_draft(app, req))
            .await?
    }

    /// Applies a catalog template entry to a Provider Studio model draft.
    pub fn apply_provider_studio_catalog_template(
        &self,
        req: ProviderStudioCatalogTemplateRequest,
    ) -> Result<ProviderStudioModelDraftResponse, ApplicationError> {
        let ProviderStudioCatalogTemplateRequest {
            provider_id,
            model_id,
            catalog_model_id,
            model_value,
            clear,
        } = req;
        let provider_id = provider_id.as_deref();
        let model_id = model_id.as_deref();
        // Selecting an entry records its id on the route; every other field the
        // route sets overrides that entry. Clearing removes the id so the route
        // resolves the catalog automatically again.
        let (value, matched_catalog) = if clear {
            let value =
                agena_api::resource::model_catalog::clear_catalog_template_from_model_value(
                    model_value,
                )
                .map_err(|error| {
                    ApplicationError::bad_request_with_diagnostic(
                        "The model configuration is invalid.",
                        error,
                    )
                })?;
            let auto_catalog = model_id
                .map(str::trim)
                .filter(|value| !value.is_empty())
                .and_then(|id| {
                    let candidates =
                        agena_api::resource::model_catalog::catalog_lookup_candidates(id);
                    let entries = self.lookup_model_catalog_models(&candidates);
                    agena_api::resource::model_catalog::preferred_catalog_model_for_lookup_ids(
                        &entries,
                        &candidates,
                    )
                    .cloned()
                });
            (value, auto_catalog)
        } else {
            let catalog_model_id = catalog_model_id.trim();
            let catalog = self
                .lookup_model_catalog_models(&[catalog_model_id.to_owned()])
                .into_iter()
                .find(|entry| entry.model_id == catalog_model_id)
                .ok_or_else(|| ApplicationError::not_found("catalog model not found"))?;
            let value = agena_api::resource::model_catalog::apply_catalog_template_to_model_value(
                model_value,
                &catalog,
            )
            .map_err(|error| {
                ApplicationError::bad_request_with_diagnostic(
                    "The model configuration is invalid.",
                    error,
                )
            })?;
            (value, Some(catalog))
        };
        let provider_id = provider_id.map(str::trim).filter(|value| !value.is_empty());
        let catalog_defaults = matched_catalog
            .as_ref()
            .map(|entry| {
                agena_api::resource::model_catalog::provider_model_overlay_to_json(
                    agena_api::resource::model_catalog::catalog_model_to_provider_model_overlay(
                        entry,
                        provider_id,
                    ),
                )
            })
            .transpose()
            .map_err(|error| {
                ApplicationError::internal_error_with_context(
                    "failed to serialize catalog model defaults",
                    &error,
                )
            })?;
        Ok(ProviderStudioModelDraftResponse {
            value,
            catalog_defaults,
            catalog_model_id: matched_catalog.map(|entry| entry.model_id),
        })
    }
}
