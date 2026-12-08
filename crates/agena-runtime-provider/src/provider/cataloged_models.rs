use agena_domain::*;
use agena_provider::{
    AgenaToolMode, PromptCacheShape, ProviderCompactionOutput, ProviderImageCapabilities,
    ProviderImageRequest, ProviderImageResponse, ProviderNativeToolsConfig, StreamResumePolicy,
    apply_configured_definition_as_baseline, merge_catalog_baseline_speed_modes,
    merge_catalog_baseline_thinking_modes,
};

use std::{collections::BTreeMap, sync::Arc};

use async_trait::async_trait;
use futures_core::Stream;

use crate::ProviderError;
use agena_provider::catalog_model_id_for_raw;

use super::core::{
    ForwardingModelRuntime, impl_model_runtime_base_via_adapter_methods,
    impl_model_runtime_target_defaults, impl_model_runtime_target_methods,
};
use super::{CompletionResponse, ModelRuntime};
use agena_provider::{
    CompletionRequest, CompletionStreamEvent, ConfiguredModelDefinition, ProviderModelCatalog,
};

#[derive(Clone)]
/// Provider that serves models from the catalog.
pub struct CatalogedModelsProvider {
    target: Arc<dyn ModelRuntime>,
    provider: Arc<ProviderModelCatalog>,
}

impl CatalogedModelsProvider {
    /// Wraps `target` with `provider` catalog baselines, returning `target` unchanged if the catalog is empty.
    #[allow(clippy::new_ret_no_self)]
    pub fn new(
        target: Arc<dyn ModelRuntime>,
        provider: ProviderModelCatalog,
    ) -> Arc<dyn ModelRuntime> {
        if provider.models.is_empty() {
            target
        } else {
            Arc::new(Self {
                target,
                provider: Arc::new(provider),
            })
        }
    }

    fn provider_definition(&self, model: &ModelId) -> Option<&ConfiguredModelDefinition> {
        // A route pinned to a catalog entry is described by that entry; the
        // pin lives on the saved route, so the route definition itself is
        // resolved by the target. Fall back to the catalog's automatic match.
        self.target
            .catalog_model_id_pin(None, model)
            .as_deref()
            .and_then(|catalog_model_id| self.provider.models.get(catalog_model_id))
            .or_else(|| {
                self.provider.models.get(model.as_ref()).or_else(|| {
                    catalog_model_id_for_raw(model.as_ref())
                        .as_deref()
                        .and_then(|catalog_model_id| self.provider.models.get(catalog_model_id))
                })
            })
    }

    fn using_configured_definition<T>(
        &self,
        model: &ModelId,
        base: T,
        map: impl FnOnce(T, &ConfiguredModelDefinition) -> T,
    ) -> T {
        match self.provider_definition(model) {
            Some(configured) => map(base, configured),
            None => base,
        }
    }

    fn apply_catalog_model_id(&self, model_id: &ModelId, model: &mut Model) -> Option<String> {
        let catalog_model_id = self
            .target
            .catalog_model_id_pin(model.adapter_id.as_ref(), model_id)
            .or_else(|| catalog_model_id_for_raw(model_id.as_ref()))?;
        model.catalog_model_id = Some(ModelId::new(catalog_model_id.clone()));
        Some(catalog_model_id)
    }

    fn apply_to_model(&self, model_id: &ModelId, mut model: Model) -> Model {
        self.apply_catalog_model_id(model_id, &mut model);
        if let Some(definition) = self.provider_definition(model_id) {
            // The catalog entry is the baseline; a display name the route saved
            // is an override, so it wins over the entry's name just as every
            // other route field does.
            if let Some(display_name) = &definition.display_name
                && model
                    .display_name
                    .as_deref()
                    .is_none_or(|current| current == model.id.as_ref())
            {
                model.display_name = Some(display_name.clone());
            }
            let capability_fallback = self
                .target
                .model_capabilities_for_adapter(model.adapter_id.as_ref(), model_id);
            let metadata_fallback = self
                .target
                .model_metadata_for_adapter(model.adapter_id.as_ref(), model_id);
            model = apply_configured_definition_as_baseline(
                definition,
                &capability_fallback,
                &metadata_fallback,
                model,
            );
        }
        // Applied last so the route's own display name wins over the entry's,
        // matching how every other route field overrides the catalog baseline.
        if let Some(display_name) = self
            .target
            .catalog_route_display_name(model.adapter_id.as_ref(), model_id)
        {
            model.display_name = Some(display_name);
        }
        model
    }
}

#[async_trait]
impl ForwardingModelRuntime for CatalogedModelsProvider {
    fn target(&self) -> &dyn ModelRuntime {
        self.target.as_ref()
    }
}

#[async_trait]
impl ModelRuntime for CatalogedModelsProvider {
    fn id(&self) -> &str {
        self.target.id()
    }

    impl_model_runtime_target_defaults!();

    impl_model_runtime_base_via_adapter_methods! {
        fn model_capabilities / model_capabilities_for_adapter (&self, model: &ModelId) -> ModelCapabilities;
        fn model_metadata / model_metadata_for_adapter (&self, model: &ModelId) -> ModelMetadata;
        fn model_thinking_modes / model_thinking_modes_for_adapter (&self, model: &ModelId) -> Vec<ModelThinkingMode>;
        fn model_speed_modes / model_speed_modes_for_adapter (&self, model: &ModelId) -> BTreeMap<String, ModelSpeedMode>;
        fn supports_prompt_continuation / supports_prompt_continuation_for_adapter (&self, model: &ModelId) -> bool;
        fn prompt_cache_shape / prompt_cache_shape_for_adapter (&self, model: &ModelId) -> Option<PromptCacheShape>;
        fn provider_native_tools_config / provider_native_tools_config_for_adapter (&self, model: &ModelId) -> ProviderNativeToolsConfig;
        fn agena_tool_mode / agena_tool_mode_for_adapter (&self, model: &ModelId) -> AgenaToolMode;
    }

    impl_model_runtime_target_methods! {
        fn native_compaction_enabled / native_compaction_enabled_for_adapter (&self, model: &ModelId) -> bool;
        fn compaction_config / compaction_config_for_adapter (&self, model: &ModelId) -> ModelCompactionConfig;
        fn agena_tool_mode_override / agena_tool_mode_override_for_adapter (&self, model: &ModelId) -> Option<AgenaToolMode>;
    }

    fn catalog_model_id_pin(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> Option<String> {
        self.target.catalog_model_id_pin(adapter_id, model)
    }

    fn catalog_route_display_name(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> Option<String> {
        self.target.catalog_route_display_name(adapter_id, model)
    }

    fn agena_tool_mode_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> AgenaToolMode {
        if let Some(mode) = self
            .target
            .agena_tool_mode_override_for_adapter(adapter_id, model)
        {
            return mode;
        }
        let inherited = self.target.agena_tool_mode_for_adapter(adapter_id, model);
        if inherited.is_disabled() {
            return inherited;
        }
        self.using_configured_definition(model, inherited, |inherited, definition| {
            definition
                .capabilities
                .feature_support(agena_provider::ModelCapabilityFeature::ToolCalling)
                .map(|support| AgenaToolMode::from_tool_calling_support(Some(support)))
                .unwrap_or(inherited)
        })
    }

    fn validate_media_inputs_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
        attachments: &[agena_domain::AttachmentItem],
    ) -> Result<(), ProviderError> {
        self.target
            .validate_media_inputs_for_adapter(adapter_id, model, attachments)
    }

    fn validate_provider_native_tools_request(
        &self,
        adapter_id: Option<&AdapterId>,
        request: &CompletionRequest,
    ) -> Result<(), ProviderError> {
        self.target
            .validate_provider_native_tools_request(adapter_id, request)
    }

    fn model_capabilities_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> ModelCapabilities {
        let primary = self
            .target
            .model_capabilities_for_adapter(adapter_id, model);
        self.using_configured_definition(model, primary, |primary, configured| {
            primary.merged_with_fallbacks_from(
                &configured
                    .capabilities
                    .apply_to(ModelCapabilities::default()),
            )
        })
    }

    fn model_metadata_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> ModelMetadata {
        let metadata = self.target.model_metadata_for_adapter(adapter_id, model);
        self.using_configured_definition(model, metadata, |metadata, configured| {
            metadata.merged_with_fallbacks_from(&configured.metadata())
        })
    }

    fn model_thinking_modes_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> Vec<ModelThinkingMode> {
        let modes = self
            .target
            .model_thinking_modes_for_adapter(adapter_id, model);
        self.using_configured_definition(model, modes, |modes, configured| {
            merge_catalog_baseline_thinking_modes(modes, &configured.thinking_modes)
        })
    }

    fn model_speed_modes_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> BTreeMap<String, ModelSpeedMode> {
        self.using_configured_definition(
            model,
            self.target.model_speed_modes_for_adapter(adapter_id, model),
            |modes, configured| merge_catalog_baseline_speed_modes(modes, &configured.speed_modes),
        )
    }

    fn supports_prompt_continuation_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> bool {
        self.target
            .supports_prompt_continuation_for_adapter(adapter_id, model)
    }

    fn prompt_cache_shape_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> Option<PromptCacheShape> {
        self.target
            .prompt_cache_shape_for_adapter(adapter_id, model)
            .map(|mut shape| {
                shape.insert_string(
                    "agena.tools.mode",
                    self.agena_tool_mode_for_adapter(adapter_id, model).as_str(),
                );
                shape
            })
    }

    fn provider_native_tools_config_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> ProviderNativeToolsConfig {
        self.target
            .provider_native_tools_config_for_adapter(adapter_id, model)
    }

    fn image_capabilities_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> Option<ProviderImageCapabilities> {
        self.target
            .image_capabilities_for_adapter(adapter_id, model)
    }

    async fn discover_models(
        &self,
    ) -> Result<agena_provider::ProviderModelDiscovery, ProviderError> {
        let mut discovery = self.target.discover_models().await?;
        for entry in &mut discovery.models {
            self.apply_catalog_model_id(&entry.model.id.clone(), &mut entry.model);
            entry.model = self.apply_to_model(&entry.model.id.clone(), entry.model.clone());
        }
        Ok(discovery)
    }

    fn configured_models(&self) -> Vec<Model> {
        self.target
            .configured_models()
            .into_iter()
            .map(|model| self.apply_to_model(&model.id.clone(), model))
            .collect()
    }

    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        let discovery = self.list_models_with_discovery().await?;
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

    async fn list_models_with_discovery(
        &self,
    ) -> Result<agena_provider::ProviderModelDiscovery, ProviderError> {
        use agena_provider::{DiscoveredProviderModel, ModelDiscoverySource};

        let mut discovery = self.target.list_models_with_discovery().await?;
        // Preserve the existing error when discovery returned no models
        // from any adapter. Public catalog entries do not prove discovery.
        if discovery.models.is_empty() && !discovery.complete {
            return Ok(discovery);
        }
        let models = &mut discovery.models;
        let mut listed = std::collections::BTreeSet::new();
        let mut listed_catalog_ids = std::collections::BTreeSet::new();
        for entry in models.iter_mut() {
            let model = &mut entry.model;
            listed.insert(model.id.to_string());
            if let Some(catalog_model_id) = self.apply_catalog_model_id(&model.id.clone(), model) {
                listed_catalog_ids.insert(catalog_model_id);
            }
            *model = self.apply_to_model(&model.id.clone(), model.clone());
        }

        for model_id in &self.provider.appendable_model_ids {
            if listed.contains(model_id.as_str())
                || listed_catalog_ids.contains(model_id.as_str())
                || models.iter().any(|entry| {
                    let model = &entry.model;
                    model.id.as_ref() == AsRef::<str>::as_ref(model_id)
                        || model.catalog_model_id.as_ref().map(AsRef::<str>::as_ref)
                            == Some(AsRef::<str>::as_ref(model_id))
                })
            {
                continue;
            }
            let model_id = ModelId::new(model_id.clone());
            let base = Model {
                provider_id: ProviderId::new(self.target.id()),
                adapter_id: None,
                id: ModelId::new(model_id.as_ref()),
                catalog_model_id: Some(model_id.clone()),
                display_name: None,
                native_compaction: self.native_compaction_enabled(&model_id),
                capabilities: self.model_capabilities(&model_id),
                metadata: self.model_metadata(&model_id),
                thinking_modes: self.model_thinking_modes(&model_id),
                speed_modes: self.model_speed_modes(&model_id),
            };
            models.push(DiscoveredProviderModel {
                model: self.apply_to_model(&model_id, base),
                source: ModelDiscoverySource::Configured,
            });
        }
        Ok(discovery)
    }

    async fn complete(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        self.forward_complete(None, request).await
    }

    async fn execute_image(
        &self,
        model: &ModelId,
        request: ProviderImageRequest,
    ) -> Result<ProviderImageResponse, ProviderError> {
        self.target.execute_image(model, request).await
    }

    async fn execute_image_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
        request: ProviderImageRequest,
    ) -> Result<ProviderImageResponse, ProviderError> {
        self.target
            .execute_image_for_adapter(adapter_id, model, request)
            .await
    }

    async fn complete_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        self.forward_complete(adapter_id, request).await
    }

    async fn compact_conversation(
        &self,
        request: CompletionRequest,
    ) -> Result<Option<ProviderCompactionOutput>, ProviderError> {
        self.forward_compact_conversation(None, request).await
    }

    async fn compact_conversation_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        request: CompletionRequest,
    ) -> Result<Option<ProviderCompactionOutput>, ProviderError> {
        self.forward_compact_conversation(adapter_id, request).await
    }

    async fn complete_stream(
        &self,
        request: CompletionRequest,
    ) -> Result<
        std::pin::Pin<Box<dyn Stream<Item = Result<CompletionStreamEvent, ProviderError>> + Send>>,
        ProviderError,
    > {
        self.forward_complete_stream(None, request).await
    }

    async fn complete_stream_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        request: CompletionRequest,
    ) -> Result<
        std::pin::Pin<Box<dyn Stream<Item = Result<CompletionStreamEvent, ProviderError>> + Send>>,
        ProviderError,
    > {
        self.forward_complete_stream(adapter_id, request).await
    }
}
