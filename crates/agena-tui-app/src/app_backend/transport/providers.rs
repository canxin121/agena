//! Provider Studio drafts, mutations, model catalog, and model resolution on [`TuiBackend`].

use std::collections::HashMap;

use agena_api::management::provider::{
    ProviderAdapterModelsResource, ProviderStudioDeleteAdapterRequest,
    ProviderStudioDeleteModelRequest, ProviderStudioDeleteProviderRequest,
    ProviderStudioDraftModelsRequest, ProviderStudioSaveAdapterRequest,
    ProviderStudioSaveDraftRequest, ProviderStudioSaveModelRequest, ProviderStudioSaveResult,
};
use agena_api::resource::{ProviderSummaryResource, RunOptions};
use agena_client::ClientError;
use agena_provider::draft::ProviderConfigDraft;
use anyhow::{Context, Result, bail};

use super::TuiBackend;
use super::config_mapping::{
    ProviderStudioSaveFailure, load_configured_provider_models, provider_studio_client_error,
    provider_studio_transport_error,
};

impl TuiBackend {
    /// Build the Provider Studio draft from the authenticated server snapshot.
    /// Draft reads stay synchronous because provider-workbench navigation runs
    /// in the terminal event loop; the cache is refreshed at connect and after
    /// every provider mutation.
    pub fn provider_config_draft(
        &self,
        provider_id: Option<&str>,
    ) -> std::result::Result<agena_provider::draft::ProviderConfigDraft, anyhow::Error> {
        let Some(provider_id) = provider_id.map(str::trim).filter(|value| !value.is_empty()) else {
            return Ok(ProviderConfigDraft::new_empty());
        };
        self.inner
            .provider_drafts
            .try_read()
            .ok()
            .and_then(|guard| guard.get(provider_id).cloned())
            .ok_or_else(|| anyhow::anyhow!(format!("provider draft is not loaded: {provider_id}")))
    }

    pub(crate) async fn list_draft_provider_adapter_models(
        &self,
        draft: &agena_provider::draft::ProviderConfigDraft,
        adapter_ids: &[String],
    ) -> std::result::Result<
        agena_api::resource::ProviderAdapterModelsResponse,
        ProviderStudioSaveFailure,
    > {
        self.client()
            .list_provider_studio_draft_models(&ProviderStudioDraftModelsRequest {
                draft: draft.clone(),
                adapter_ids: adapter_ids.to_vec(),
            })
            .await
            .map_err(provider_studio_client_error)
    }

    pub fn provider_model_draft_value(
        &self,
        draft: &agena_provider::draft::ProviderConfigDraft,
        adapter_id: &str,
        model_id: &str,
        provider_model: Option<&agena_api::resource::ProviderModelResource>,
    ) -> std::result::Result<serde_json::Value, anyhow::Error> {
        let adapter_id = adapter_id.trim();
        let model_id = model_id.trim();
        if adapter_id.is_empty() || model_id.is_empty() {
            return Err(anyhow::anyhow!("adapter id and model id are required",));
        }
        if let Some(provider_id) = draft.source_provider_id.as_deref()
            && let Some(value) = self.config_sources().and_then(|sources| {
                sources
                    .file
                    .get("providers")?
                    .get(provider_id)?
                    .get("adapters")?
                    .get(adapter_id)?
                    .get("models")?
                    .get(model_id)
                    .cloned()
            })
            && !value.is_null()
        {
            return Ok(value);
        }
        agena_api::resource::model_catalog::provider_model_draft_value_from_resource(
            model_id,
            provider_model,
        )
        .map_err(|error| {
            anyhow::Error::from(error).context("failed to serialize provider model draft settings")
        })
    }

    pub(crate) async fn save_provider_draft(
        &self,
        draft: agena_provider::draft::ProviderConfigDraft,
        adapter_model_lists: &[agena_api::resource::ProviderAdapterModelsResource],
        selected_adapter_ids: &[String],
        selected_model_keys: &std::collections::BTreeSet<String>,
        model_config_values: &std::collections::BTreeMap<String, serde_json::Value>,
    ) -> std::result::Result<ProviderStudioSaveResult, ProviderStudioSaveFailure> {
        let result = self
            .client()
            .save_provider_studio_draft(&ProviderStudioSaveDraftRequest {
                draft,
                adapter_models: adapter_model_lists.to_vec(),
                selected_adapter_ids: selected_adapter_ids.to_vec(),
                selected_model_keys: selected_model_keys.clone(),
                model_config_values: model_config_values.clone(),
            })
            .await;
        self.finish_provider_studio_save(result).await
    }

    pub(crate) async fn save_provider_adapter_matches(
        &self,
        draft: ProviderConfigDraft,
        adapter: ProviderAdapterModelsResource,
    ) -> std::result::Result<ProviderStudioSaveResult, ProviderStudioSaveFailure> {
        let result = self
            .client()
            .save_provider_studio_adapter(&ProviderStudioSaveAdapterRequest { draft, adapter })
            .await;
        self.finish_provider_studio_save(result).await
    }

    pub(crate) async fn save_provider_model_value(
        &self,
        draft: ProviderConfigDraft,
        adapter_id: &str,
        model_id: &str,
        value: serde_json::Value,
    ) -> std::result::Result<ProviderStudioSaveResult, ProviderStudioSaveFailure> {
        let result = self
            .client()
            .save_provider_studio_model(&ProviderStudioSaveModelRequest {
                draft,
                adapter_id: adapter_id.to_owned(),
                model_id: model_id.to_owned(),
                value,
            })
            .await;
        self.finish_provider_studio_save(result).await
    }

    pub(crate) async fn delete_provider_model(
        &self,
        draft: ProviderConfigDraft,
        adapter_id: &str,
        model_id: &str,
    ) -> std::result::Result<ProviderStudioSaveResult, ProviderStudioSaveFailure> {
        let result = self
            .client()
            .delete_provider_studio_model(&ProviderStudioDeleteModelRequest {
                draft,
                adapter_id: adapter_id.to_owned(),
                model_id: model_id.to_owned(),
            })
            .await;
        self.finish_provider_studio_save(result).await
    }

    pub(crate) async fn delete_provider(
        &self,
        provider_id: &str,
    ) -> std::result::Result<ProviderStudioSaveResult, ProviderStudioSaveFailure> {
        let result = self
            .client()
            .delete_provider_studio_provider(&ProviderStudioDeleteProviderRequest {
                provider_id: provider_id.to_owned(),
                delete_credential: false,
            })
            .await;
        self.finish_provider_studio_save(result).await
    }

    pub(crate) async fn delete_provider_adapter(
        &self,
        draft: ProviderConfigDraft,
        adapter_id: &str,
    ) -> std::result::Result<ProviderStudioSaveResult, ProviderStudioSaveFailure> {
        let result = self
            .client()
            .delete_provider_studio_adapter(&ProviderStudioDeleteAdapterRequest {
                draft,
                adapter_id: adapter_id.to_owned(),
            })
            .await;
        self.finish_provider_studio_save(result).await
    }

    async fn finish_provider_studio_save(
        &self,
        result: Result<ProviderStudioSaveResult, ClientError>,
    ) -> Result<ProviderStudioSaveResult, ProviderStudioSaveFailure> {
        let result = result.map_err(provider_studio_client_error)?;
        self.refresh_config_sources()
            .await
            .map_err(provider_studio_transport_error)?;
        self.refresh_provider_runtime_snapshot()
            .await
            .map_err(provider_studio_transport_error)?;
        Ok(result)
    }

    pub(super) async fn refresh_provider_drafts(&self) -> Result<()> {
        let providers = self.inner.providers.read().await.clone();
        let mut drafts = self.inner.provider_drafts.read().await.clone();
        drafts.retain(|provider_id, _| {
            providers
                .iter()
                .any(|provider| provider.provider_id == *provider_id)
        });
        let mut failures = Vec::new();
        for provider in providers {
            let provider_id = provider.provider_id;
            match self
                .client()
                .get_provider_studio_draft(Some(&provider_id))
                .await
            {
                Ok(draft) => {
                    drafts.insert(provider_id, draft);
                }
                Err(error) => failures.push(format!("{provider_id}: {error}")),
            }
        }
        *self.inner.provider_drafts.write().await = drafts;
        if failures.is_empty() {
            Ok(())
        } else {
            tracing::warn!(
                failed_provider_count = failures.len(),
                diagnostics = ?failures,
                "some Provider Studio drafts could not be refreshed"
            );
            bail!(
                "failed to refresh {} Provider Studio draft(s): {}",
                failures.len(),
                failures.join("; ")
            )
        }
    }

    pub(crate) async fn refresh_provider_runtime_snapshot(&self) -> Result<()> {
        let providers = self.client().list_providers().await?;
        let mut models = HashMap::new();
        let mut configured_adapter_models = HashMap::new();
        let mut drafts = self
            .inner
            .provider_drafts
            .try_read()
            .ok()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        drafts.retain(|provider_id, _| {
            providers
                .iter()
                .any(|provider| provider.provider_id == *provider_id)
        });
        for provider in &providers {
            let (configured, local_models) =
                load_configured_provider_models(self.client(), provider).await?;
            models.insert(provider.provider_id.clone(), local_models);
            configured_adapter_models.insert(provider.provider_id.clone(), configured);

            match self
                .client()
                .get_provider_studio_draft(Some(&provider.provider_id))
                .await
            {
                Ok(draft) => {
                    drafts.insert(provider.provider_id.clone(), draft);
                }
                Err(error) => {
                    tracing::warn!(provider_id = %provider.provider_id, %error, "Provider Studio draft could not be refreshed")
                }
            }
        }
        *self.inner.providers.write().await = providers;
        *self.inner.models.write().await = models;
        *self.inner.configured_provider_adapter_models.write().await = configured_adapter_models;
        *self.inner.provider_drafts.write().await = drafts;
        self.refresh_runtime_status_cache().await?;
        Ok(())
    }

    pub async fn list_providers(&self) -> Result<Vec<ProviderSummaryResource>> {
        Ok(self.provider_summaries())
    }

    pub(crate) fn provider_summaries(&self) -> Vec<ProviderSummaryResource> {
        self.inner
            .providers
            .try_read()
            .ok()
            .map(|guard| guard.clone())
            .unwrap_or_default()
    }

    pub(crate) fn list_local_provider_models(
        &self,
        provider_id: &str,
    ) -> Result<Vec<agena_domain::Model>> {
        let models = self.inner.models.try_read().map_err(|error| {
            anyhow::anyhow!("provider model cache is busy while reading {provider_id}: {error}")
        })?;
        Ok(models.get(provider_id.trim()).cloned().unwrap_or_default())
    }

    pub(crate) fn configured_provider_adapter_models(
        &self,
        provider_id: &str,
    ) -> Vec<agena_api::resource::ProviderAdapterModelsResource> {
        self.inner
            .configured_provider_adapter_models
            .try_read()
            .ok()
            .and_then(|guard| guard.get(provider_id.trim()).cloned())
            .unwrap_or_default()
    }

    /// The cached model-catalog page, if one has been loaded from the server.
    /// Synchronous because the settings studio reads model counts inside the
    /// TUI event loop. An empty response is returned when nothing is cached
    /// yet, so sync consumers can render without blocking on HTTP.
    pub(crate) fn model_catalog(&self) -> agena_api::resource::ModelCatalogListResponse {
        self.inner
            .model_catalog
            .try_read()
            .ok()
            .and_then(|guard| guard.clone())
            .unwrap_or_else(agena_api::resource::ModelCatalogListResponse::empty)
    }

    /// Fetch a model-catalog page from the server and cache it for
    /// synchronous readers.
    pub(crate) async fn refresh_model_catalog_cache(
        &self,
        query: &str,
        offset: usize,
        limit: usize,
    ) -> Result<()> {
        let response = self
            .inner
            .client
            .model_catalog(query, None, offset, limit)
            .await
            .context("failed to load the model catalog from the server")?;
        *self.inner.model_catalog.write().await = Some(response);
        Ok(())
    }

    pub(crate) async fn match_model_catalog_models(
        &self,
        model_ids: &[String],
    ) -> Result<Vec<agena_api::resource::CatalogModelMatchResource>> {
        let response = self
            .inner
            .client
            .model_catalog_matches(model_ids)
            .await
            .context("failed to match provider models against the model catalog")?;
        Ok(response.items)
    }

    pub(crate) fn configured_model(
        &self,
        model: &agena_domain::ModelRef,
    ) -> Option<agena_domain::Model> {
        let models = match self.list_local_provider_models(model.provider_id.as_ref()) {
            Ok(models) => models,
            Err(error) => {
                tracing::warn!(
                    provider_id = %model.provider_id,
                    model_id = %model.model_id,
                    diagnostic = %agena_failure::diagnostic::format_error_chain_with_context(
                        "read the TUI provider model cache",
                        error.as_ref(),
                    ),
                    "configured model lookup could not read the current cache"
                );
                return None;
            }
        };
        models.into_iter().find(|candidate| {
            candidate.id == model.model_id
                && model
                    .adapter_id
                    .as_ref()
                    .is_none_or(|adapter_id| candidate.adapter_id.as_ref() == Some(adapter_id))
        })
    }

    pub fn resolved_model_for_run_options(
        &self,
        request: &RunOptions,
    ) -> std::result::Result<agena_domain::ModelRef, anyhow::Error> {
        if let Some(model) = request.model.as_ref() {
            return match model.adapter_id.as_deref() {
                Some(adapter_id) => agena_domain::ModelRef::try_new_with_adapter(
                    model.provider_id.as_str(),
                    adapter_id,
                    model.model_id.as_str(),
                ),
                None => agena_domain::ModelRef::try_new(
                    model.provider_id.as_str(),
                    model.model_id.as_str(),
                ),
            }
            .map_err(|error| {
                let context = format!("run option contains an invalid model reference: {error}");
                anyhow::Error::from(error).context(context)
            });
        }
        if let Some(selection) = self.global_default_selection()
            && let (Some(provider_id), Some(model_id)) =
                (selection.provider.as_deref(), selection.model.as_deref())
        {
            return match selection.adapter.as_deref() {
                Some(adapter_id) => {
                    agena_domain::ModelRef::try_new_with_adapter(provider_id, adapter_id, model_id)
                }
                None => agena_domain::ModelRef::try_new(provider_id, model_id),
            }
            .map_err(|error| {
                let context = format!("global default model reference is invalid: {error}");
                anyhow::Error::from(error).context(context)
            });
        }
        Err(anyhow::Error::new(crate::UiFailure::message(
            "model is required; select a model or configure the global default model before running",
        )))
    }

    pub fn resolved_model_default_modes(
        &self,
        request: &RunOptions,
    ) -> (Option<String>, Option<String>) {
        let Ok(model_ref) = self.resolved_model_for_run_options(request) else {
            return (None, None);
        };
        let Some(model) = self.configured_model(&model_ref) else {
            return (None, None);
        };
        let configured_modes = if request.model.is_none() {
            self.global_default_selection().filter(|selection| {
                selection.provider.as_deref() == Some(model_ref.provider_id.as_ref())
                    && selection.model.as_deref() == Some(model_ref.model_id.as_ref())
                    && selection.adapter.as_deref()
                        == model_ref
                            .adapter_id
                            .as_ref()
                            .map(|adapter| adapter.as_ref())
            })
        } else {
            None
        };
        let thinking = model
            .thinking_modes
            .iter()
            .find(|mode| mode.is_default)
            .or_else(|| model.thinking_modes.first())
            .and_then(|mode| mode.selector().map(|selector| selector.into_owned()));
        let speed = model
            .speed_modes
            .iter()
            .find(|(_, mode)| mode.is_default)
            .map(|(name, _)| name.clone());
        (
            configured_modes
                .as_ref()
                .and_then(|selection| selection.thinking_mode.clone())
                .or(thinking),
            configured_modes
                .as_ref()
                .and_then(|selection| selection.speed_mode.clone())
                .or(speed),
        )
    }

    fn global_default_selection(&self) -> Option<agena_domain::ModelSelectionConfig> {
        if let Some(selection) = self
            .runtime_status()
            .and_then(|status| status.default_selection)
        {
            return Some(agena_domain::ModelSelectionConfig {
                provider: selection.provider,
                adapter: selection.adapter,
                model: selection.model,
                thinking_mode: selection.thinking_mode,
                speed_mode: selection.speed_mode,
                verbosity: selection.verbosity,
                parallel_tool_calls: None,
            });
        }
        self.config_sources().and_then(|sources| {
            sources
                .effective
                .get("providers")
                .and_then(|providers| providers.get("default_selection"))
                .and_then(|value| {
                    serde_json::from_value::<agena_domain::ModelSelectionConfig>(value.clone()).ok()
                })
        })
    }
}
