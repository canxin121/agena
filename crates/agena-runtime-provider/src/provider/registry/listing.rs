use super::{
    BTreeMap, BreakerKey, Dependency, HashMap, Model, ModelCapabilities, ModelMetadata, ModelRef,
    ModelSpeedMode, ModelThinkingMode, ProviderError, ProviderRegistry, prepare_listed_model,
    request_deadline,
};
use agena_provider::{
    AdapterDiscoveryStatus, AgenaToolMode, ProviderModelDiscovery, ProviderModelSource,
};

impl ProviderRegistry {
    /// Discovers models from `provider_id`, hydrates metadata, and updates the cached selection inventory.
    pub async fn discover_models(
        &self,
        provider_id: &str,
    ) -> Result<ProviderModelDiscovery, ProviderError> {
        let provider = self.require_provider(provider_id)?;
        let key = BreakerKey::new(provider_id, None, Dependency::Discovery);
        let mut discovery = self
            .call_with_retry(&key, "discover_models", request_deadline(), || {
                provider.discover_models()
            })
            .await?;
        for entry in &mut discovery.models {
            prepare_listed_model(provider.as_ref(), provider_id, &mut entry.model, true);
        }
        discovery.models.sort_by(|a, b| {
            (&a.model.adapter_id, &a.model.id).cmp(&(&b.model.adapter_id, &b.model.id))
        });
        discovery
            .models
            .dedup_by(|a, b| a.model.adapter_id == b.model.adapter_id && a.model.id == b.model.id);
        self.remember_model_inventory(provider_id, &discovery);
        Ok(discovery)
    }

    /// Lists models from `provider_id` (including catalog appendables), deduplicates them, and updates inventory.
    pub async fn list_models(&self, provider_id: &str) -> Result<Vec<Model>, ProviderError> {
        let provider = self.require_provider(provider_id)?;
        let key = BreakerKey::new(provider_id, None, Dependency::Discovery);
        let mut discovery = self
            .call_with_retry(&key, "list_models", request_deadline(), || {
                provider.list_models_with_discovery()
            })
            .await?;
        for entry in &mut discovery.models {
            prepare_listed_model(provider.as_ref(), provider_id, &mut entry.model, true);
        }
        let mut seen = std::collections::HashSet::new();
        discovery
            .models
            .retain(|entry| seen.insert((entry.model.adapter_id.clone(), entry.model.id.clone())));
        self.remember_model_inventory(provider_id, &discovery);
        if discovery.models.is_empty() && !discovery.complete {
            return Err(ProviderError::Provider(
                "adapter model discovery failed".into(),
            ));
        }
        Ok(discovery
            .models
            .into_iter()
            .map(|entry| entry.model)
            .collect())
    }

    fn remember_model_inventory(&self, provider_id: &str, discovery: &ProviderModelDiscovery) {
        let statuses = discovery
            .adapters
            .iter()
            .map(|adapter| (&adapter.adapter_id, adapter.status))
            .collect::<HashMap<_, _>>();
        let mut updates = HashMap::<_, Vec<Model>>::new();
        for adapter in &discovery.adapters {
            if adapter.status != AdapterDiscoveryStatus::Failed {
                updates.entry(adapter.adapter_id.clone()).or_default();
            }
        }
        for entry in &discovery.models {
            if statuses.get(&entry.model.adapter_id) != Some(&AdapterDiscoveryStatus::Failed) {
                updates
                    .entry(entry.model.adapter_id.clone())
                    .or_default()
                    .push(entry.model.clone());
            }
        }
        let updates = updates
            .into_iter()
            .map(|(adapter, models)| (adapter, models.into()))
            .collect::<Vec<_>>();
        let mut inventory = self
            .inventory
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let provider = inventory.entry(provider_id.to_owned()).or_default();
        if discovery.complete {
            provider.clear();
        }
        provider.extend(updates);
    }

    /// Native configured routes plus the last successfully discovered inventory.
    /// Listing choices never performs network discovery.
    pub fn selection_model_inventory(&self) -> Vec<Model> {
        let snapshots = {
            let cached = self
                .inventory
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            cached
                .values()
                .flat_map(|adapters| adapters.values().cloned())
                .collect::<Vec<_>>()
        };
        let mut models = BTreeMap::new();
        for entries in snapshots {
            for model in entries.iter() {
                models.insert(model.reference().to_string(), model.clone());
            }
        }
        for (id, provider) in &self.providers {
            for mut model in provider.configured_models() {
                prepare_listed_model(provider.as_ref(), id, &mut model, true);
                models.insert(model.reference().to_string(), model);
            }
        }
        models.into_values().collect()
    }

    /// Returns resolved `ModelCapabilities` for `model`.
    pub fn model_capabilities(&self, model: &ModelRef) -> Result<ModelCapabilities, ProviderError> {
        self.use_model_ref_provider(model, |provider, adapter_id, model_id| {
            provider.model_capabilities_for_adapter(adapter_id, model_id)
        })
    }

    /// Returns resolved `ModelMetadata` for `model`.
    pub fn model_metadata(&self, model: &ModelRef) -> Result<ModelMetadata, ProviderError> {
        self.use_model_ref_provider(model, |provider, adapter_id, model_id| {
            provider.model_metadata_for_adapter(adapter_id, model_id)
        })
    }

    /// Returns the effective `AgenaToolMode` for `model`.
    pub fn agena_tool_mode(&self, model: &ModelRef) -> Result<AgenaToolMode, ProviderError> {
        self.use_model_ref_provider(model, |provider, adapter_id, model_id| {
            provider.agena_tool_mode_for_adapter(adapter_id, model_id)
        })
    }

    /// Returns available `ModelThinkingMode` presets for `model`, sorted by strength.
    pub fn model_thinking_modes(
        &self,
        model: &ModelRef,
    ) -> Result<Vec<ModelThinkingMode>, ProviderError> {
        let mut modes = self.use_model_ref_provider(model, |provider, adapter_id, model_id| {
            provider.model_thinking_modes_for_adapter(adapter_id, model_id)
        })?;
        modes.sort_by(agena_domain::compare_thinking_mode_strength);
        Ok(modes)
    }

    /// Returns configured `ModelSpeedMode` presets for `model`.
    pub fn model_speed_modes(
        &self,
        model: &ModelRef,
    ) -> Result<BTreeMap<String, ModelSpeedMode>, ProviderError> {
        self.use_model_ref_provider(model, |provider, adapter_id, model_id| {
            provider.model_speed_modes_for_adapter(adapter_id, model_id)
        })
    }
}

#[async_trait::async_trait]
impl ProviderModelSource for ProviderRegistry {
    fn provider_ids(&self) -> Vec<agena_domain::ProviderId> {
        ProviderRegistry::provider_ids(self)
            .into_iter()
            .map(agena_domain::ProviderId::new)
            .collect()
    }

    async fn list_models(
        &self,
        provider_id: &agena_domain::ProviderId,
    ) -> Result<Vec<Model>, agena_provider::ProviderCatalogError> {
        ProviderRegistry::list_models(self, provider_id.as_ref())
            .await
            .map_err(|error| agena_provider::ProviderCatalogError::operation_error(&error))
    }
}
