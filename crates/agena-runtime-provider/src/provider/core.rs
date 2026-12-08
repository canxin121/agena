use agena_provider::{
    CapabilityFamily, CapabilityResolver, PromptCacheShape, ProviderCompactionOutput,
    StreamResumePolicy,
};

use async_trait::async_trait;
use futures_core::Stream;
use futures_util::stream;
use std::collections::BTreeMap;

use crate::ProviderError;
use agena_domain::{
    AdapterId, Model, ModelCapabilities, ModelCompactionConfig, ModelId, ModelMetadata,
    ModelSpeedMode, ModelThinkingMode, ProviderId,
};
use agena_provider::AgenaToolMode;

use super::{CompletionResponse, chat_wire};
use agena_provider::CompletionRequest;
use agena_provider::CompletionStreamEvent;
use agena_provider::ProviderNativeToolsConfig;
use agena_provider::{ProviderImageCapabilities, ProviderImageRequest, ProviderImageResponse};

/// Boxed async stream of `CompletionStreamEvent` results emitted by a `ModelRuntime`.
pub type CompletionEventStream =
    std::pin::Pin<Box<dyn Stream<Item = Result<CompletionStreamEvent, ProviderError>> + Send>>;

macro_rules! impl_model_runtime_base_via_adapter_methods {
    ($(
        fn $method:ident / $adapter_method:ident (&self, model: &ModelId) -> $return:ty;
    )*) => {
        $(
            fn $method(&self, model: &ModelId) -> $return {
                self.$adapter_method(None, model)
            }
        )*
    };
}

pub(crate) use impl_model_runtime_base_via_adapter_methods;

macro_rules! impl_model_runtime_target_defaults {
    () => {
        fn default_model(&self) -> &ModelId {
            self.target.default_model()
        }

        fn default_adapter(&self) -> Option<&AdapterId> {
            self.target.default_adapter()
        }

        fn resolved_execution_adapter(
            &self,
            adapter_id: Option<&AdapterId>,
            model: &ModelId,
        ) -> Result<Option<AdapterId>, crate::ProviderError> {
            self.target.resolved_execution_adapter(adapter_id, model)
        }

        fn stream_resume_policy(&self) -> StreamResumePolicy {
            self.target.stream_resume_policy()
        }

        fn stream_resume_policy_for_adapter(
            &self,
            adapter_id: Option<&AdapterId>,
            model: &ModelId,
        ) -> StreamResumePolicy {
            self.target
                .stream_resume_policy_for_adapter(adapter_id, model)
        }
    };
}

pub(crate) use impl_model_runtime_target_defaults;

macro_rules! impl_model_runtime_target_methods {
    ($(
        fn $method:ident / $adapter_method:ident (&self, model: &ModelId) -> $return:ty;
    )*) => {
        $(
            fn $method(&self, model: &ModelId) -> $return {
                self.target.$method(model)
            }

            fn $adapter_method(
                &self,
                adapter_id: Option<&AdapterId>,
                model: &ModelId,
            ) -> $return {
                self.target.$adapter_method(adapter_id, model)
            }
        )*
    };
}

pub(crate) use impl_model_runtime_target_methods;

#[async_trait]
/// Runtime interface of a model provider.
pub trait ModelRuntime: Send + Sync {
    /// Returns the unique provider identifier.
    fn id(&self) -> &str;
    /// Returns the provider's default model identifier.
    fn default_model(&self) -> &ModelId;
    /// Returns the provider's default adapter identifier, if it routes across adapters.
    fn default_adapter(&self) -> Option<&AdapterId> {
        None
    }

    /// Trusted adapter identity used by an invocation-time guard. Multi-
    /// adapter runtimes override this with the same route selection as sends.
    fn resolved_execution_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        _model: &ModelId,
    ) -> Result<Option<AdapterId>, ProviderError> {
        Ok(adapter_id
            .cloned()
            .or_else(|| self.default_adapter().cloned()))
    }

    /// Returns the configured provider-native tool settings for `model`.
    fn provider_native_tools_config(&self, model: &ModelId) -> ProviderNativeToolsConfig {
        let _ = model;
        ProviderNativeToolsConfig::default()
    }

    /// Returns the configured provider-native tool settings for an explicit adapter and `model`.
    fn provider_native_tools_config_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> ProviderNativeToolsConfig {
        let _ = adapter_id;
        self.provider_native_tools_config(model)
    }

    /// Resolves the effective `AgenaToolMode` for `model`.
    fn agena_tool_mode(&self, model: &ModelId) -> AgenaToolMode {
        self.agena_tool_mode_override(model).unwrap_or_else(|| {
            AgenaToolMode::from_tool_calling_support(Some(
                self.model_capabilities(model).tool_calling,
            ))
        })
    }

    /// Explicit route settings or capability declarations. Returning `None`
    /// lets catalog metadata participate without treating a default as a
    /// user-selected override.
    fn agena_tool_mode_override(&self, _model: &ModelId) -> Option<AgenaToolMode> {
        None
    }

    /// Catalog entry this route was explicitly matched to, if any. Catalog
    /// decoration resolves this entry before the automatic match derived from
    /// the route's model id.
    fn catalog_model_id_pin(
        &self,
        _adapter_id: Option<&AdapterId>,
        _model: &ModelId,
    ) -> Option<String> {
        None
    }

    /// Display name the saved route sets for itself, if any. It overrides the
    /// catalog entry's name, like every other field the route writes.
    fn catalog_route_display_name(
        &self,
        _adapter_id: Option<&AdapterId>,
        _model: &ModelId,
    ) -> Option<String> {
        None
    }

    /// Returns an explicit `AgenaToolMode` override for `adapter_id` and `model`, if configured.
    fn agena_tool_mode_override_for_adapter(
        &self,
        _adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> Option<AgenaToolMode> {
        self.agena_tool_mode_override(model)
    }

    /// Resolves the effective `AgenaToolMode` for an explicit adapter and `model`.
    fn agena_tool_mode_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> AgenaToolMode {
        if let Some(mode) = self.agena_tool_mode_override_for_adapter(adapter_id, model) {
            return mode;
        }
        let inherited = self.agena_tool_mode(model);
        if inherited.is_disabled() {
            return inherited;
        }
        AgenaToolMode::from_tool_calling_support(Some(
            self.model_capabilities_for_adapter(adapter_id, model)
                .tool_calling,
        ))
    }

    /// Whether this model route is allowed to attempt provider-native
    /// conversation compaction. The default is intentionally enabled; a
    /// provider that lacks a native endpoint still returns `Ok(None)` from
    /// `compact_conversation`, which activates the ordinary local fallback.
    fn native_compaction_enabled(&self, model: &ModelId) -> bool {
        let _ = model;
        true
    }

    /// Returns whether provider-native conversation compaction is enabled for an adapter and `model`.
    fn native_compaction_enabled_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> bool {
        let _ = adapter_id;
        self.native_compaction_enabled(model)
    }

    /// Returns the compaction configuration for `model`.
    fn compaction_config(&self, model: &ModelId) -> ModelCompactionConfig {
        let _ = model;
        ModelCompactionConfig::default()
    }

    /// Returns the compaction configuration for an explicit adapter and `model`.
    fn compaction_config_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> ModelCompactionConfig {
        let _ = adapter_id;
        self.compaction_config(model)
    }

    /// Returns the provider's baseline `CapabilityFamily`, if applicable.
    fn capability_family(&self) -> Option<CapabilityFamily> {
        None
    }

    /// Returns the resolved `ModelCapabilities` for `model`.
    fn model_capabilities(&self, model: &ModelId) -> ModelCapabilities {
        match self.capability_family() {
            Some(family) => CapabilityResolver::capabilities_for_family(
                agena_provider::default_capability_registry(),
                family,
                model.as_ref(),
            ),
            None => ModelCapabilities::default(),
        }
    }

    /// Returns the resolved `ModelCapabilities` for an explicit adapter and `model`.
    fn model_capabilities_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> ModelCapabilities {
        let _ = adapter_id;
        self.model_capabilities(model)
    }

    /// Returns the resolved `ModelMetadata` for `model`.
    fn model_metadata(&self, model: &ModelId) -> ModelMetadata {
        match self.capability_family() {
            Some(family) => agena_provider::default_model_metadata_registry()
                .metadata_for_family(family, model.as_ref()),
            None => ModelMetadata::default(),
        }
    }

    /// Returns the resolved `ModelMetadata` for an explicit adapter and `model`.
    fn model_metadata_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> ModelMetadata {
        let _ = adapter_id;
        self.model_metadata(model)
    }

    /// Thinking modes this model can offer. The model catalog and the
    /// provider/model configuration declare them; the runtime never infers
    /// them from a model id, so an undeclared model simply has no thinking
    /// selector.
    fn model_thinking_modes(&self, _model: &ModelId) -> Vec<ModelThinkingMode> {
        Vec::new()
    }

    /// Returns the thinking modes available for an explicit adapter and `model`.
    fn model_thinking_modes_for_adapter(
        &self,
        _adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> Vec<ModelThinkingMode> {
        self.model_thinking_modes(model)
    }

    /// Returns the configured speed modes for `model`.
    fn model_speed_modes(&self, model: &ModelId) -> BTreeMap<String, ModelSpeedMode> {
        let _ = model;
        BTreeMap::new()
    }

    /// Returns the configured speed modes for an explicit adapter and `model`.
    fn model_speed_modes_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> BTreeMap<String, ModelSpeedMode> {
        let _ = adapter_id;
        self.model_speed_modes(model)
    }

    /// Returns the provider's default stream resume policy.
    fn stream_resume_policy(&self) -> StreamResumePolicy {
        StreamResumePolicy::Disabled
    }

    /// Returns the stream resume policy for an explicit adapter and `model`.
    fn stream_resume_policy_for_adapter(
        &self,
        _adapter_id: Option<&AdapterId>,
        _model: &ModelId,
    ) -> StreamResumePolicy {
        self.stream_resume_policy()
    }

    /// Returns `true` if `model` supports prompt continuation across turns.
    fn supports_prompt_continuation(&self, model: &ModelId) -> bool {
        let _ = model;
        false
    }

    /// Returns `true` if `adapter_id` and `model` support prompt continuation.
    fn supports_prompt_continuation_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> bool {
        let _ = adapter_id;
        self.supports_prompt_continuation(model)
    }

    /// Returns the prompt-cache identity shape for `model`, if supported.
    fn prompt_cache_shape(&self, model: &ModelId) -> Option<PromptCacheShape> {
        let _ = model;
        None
    }

    /// Returns the prompt-cache identity shape for an explicit adapter and `model`.
    fn prompt_cache_shape_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> Option<PromptCacheShape> {
        let _ = adapter_id;
        self.prompt_cache_shape(model)
    }

    /// Populates the assistant reasoning wire field on prior turns according to model metadata.
    fn backfill_assistant_reasoning_field(
        &self,
        adapter_id: Option<&AdapterId>,
        request: &mut CompletionRequest,
    ) {
        let metadata = self.model_metadata_for_adapter(adapter_id, &request.model);
        chat_wire::backfill_assistant_reasoning_field_on_request(
            request,
            metadata.assistant_reasoning_field.as_deref(),
            metadata.assistant_reasoning_interleaved.unwrap_or(false),
        );
    }

    /// Validate actual media transport before model/context preparation.
    /// Catalog capability overrides never bypass a protocol's input contract.
    fn validate_media_inputs_for_adapter(
        &self,
        _adapter_id: Option<&AdapterId>,
        _model: &ModelId,
        _attachments: &[agena_domain::AttachmentItem],
    ) -> Result<(), ProviderError> {
        Ok(())
    }

    /// Validates that any provider-native tools requested in `request` are supported by the route.
    fn validate_provider_native_tools_request(
        &self,
        adapter_id: Option<&AdapterId>,
        request: &CompletionRequest,
    ) -> Result<(), ProviderError> {
        let _ = adapter_id;
        if request.provider_native_tools.bindings().is_empty() {
            return Ok(());
        }
        Err(ProviderError::Config(format!(
            "provider `{}` model `{}` does not support configured provider-native tools",
            self.id(),
            request.model
        )))
    }

    /// Capabilities of the explicit, terminal image request port for one
    /// model route. `None` is the safe default: merely understanding image
    /// inputs or provider-native tool configuration does not make this API
    /// executable.
    fn image_capabilities(&self, model: &ModelId) -> Option<ProviderImageCapabilities> {
        let _ = model;
        None
    }

    /// Returns direct image capabilities for an explicit adapter and `model`, if supported.
    fn image_capabilities_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
    ) -> Option<ProviderImageCapabilities> {
        let _ = adapter_id;
        self.image_capabilities(model)
    }

    /// Execute a direct image request. Implementations must return the image
    /// in this call rather than asking a future model turn to choose a hosted
    /// image tool.
    async fn execute_image(
        &self,
        model: &ModelId,
        request: ProviderImageRequest,
    ) -> Result<ProviderImageResponse, ProviderError> {
        let _ = request;
        Err(ProviderError::Config(format!(
            "provider `{}` model `{model}` does not support direct image requests",
            self.id()
        )))
    }

    /// Executes a direct image request through an explicit adapter and `model`.
    async fn execute_image_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        model: &ModelId,
        request: ProviderImageRequest,
    ) -> Result<ProviderImageResponse, ProviderError> {
        let _ = adapter_id;
        self.execute_image(model, request).await
    }

    /// Routes explicitly configured on this native runtime, without discovery,
    /// network requests, or synthesizing an unconfigured default model.
    fn configured_models(&self) -> Vec<Model> {
        Vec::new()
    }

    /// Lists models available from this provider (potentially performing remote discovery).
    async fn list_models(&self) -> Result<Vec<Model>, ProviderError>;

    /// Discovers models along with per-adapter discovery status and warnings.
    async fn discover_models(
        &self,
    ) -> Result<agena_provider::ProviderModelDiscovery, ProviderError> {
        self.list_models()
            .await
            .map(agena_provider::ProviderModelDiscovery::from_models)
    }

    /// Listing with adapter outcomes for inventory updates. Catalog wrappers
    /// can retain list-only projections alongside discovery status.
    async fn list_models_with_discovery(
        &self,
    ) -> Result<agena_provider::ProviderModelDiscovery, ProviderError> {
        self.discover_models().await
    }

    /// Executes a non-streaming completion request.
    async fn complete(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError>;

    /// Executes a non-streaming completion request targeting an explicit adapter.
    async fn complete_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        let _ = adapter_id;
        self.complete(request).await
    }

    /// Provider-native conversation compaction. Providers that do not expose a
    /// dedicated compaction API return `Ok(None)` so callers can fall back to
    /// an ordinary local summarization run.
    async fn compact_conversation(
        &self,
        request: CompletionRequest,
    ) -> Result<Option<ProviderCompactionOutput>, ProviderError> {
        let _ = request;
        Ok(None)
    }

    /// Executes provider-native conversation compaction targeting an explicit adapter.
    async fn compact_conversation_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        request: CompletionRequest,
    ) -> Result<Option<ProviderCompactionOutput>, ProviderError> {
        let _ = adapter_id;
        self.compact_conversation(request).await
    }

    /// Executes a streaming completion request, defaulting to adapting `complete`.
    async fn complete_stream(
        &self,
        request: CompletionRequest,
    ) -> Result<
        std::pin::Pin<Box<dyn Stream<Item = Result<CompletionStreamEvent, ProviderError>> + Send>>,
        ProviderError,
    > {
        let response = self.complete(request).await?;
        let mut events = Vec::new();
        if let Some(reasoning) = response.reasoning_text
            && !reasoning.is_empty()
        {
            events.push(Ok(CompletionStreamEvent::ThinkingDelta {
                provider_id: response.provider_id.clone(),
                model: response.model.clone(),
                delta: reasoning,
            }));
        }
        for (index, call) in response.tool_calls.into_iter().enumerate() {
            let agena_provider::CompletionToolCall::Function {
                id,
                name,
                arguments_json,
            } = call;
            events.push(Ok(CompletionStreamEvent::ToolCallSnapshot {
                provider_id: response.provider_id.clone(),
                model: response.model.clone(),
                stream_key: if id.is_empty() {
                    format!("index:{index}")
                } else {
                    format!("id:{id}")
                },
                id: (!id.is_empty()).then_some(id),
                name: (!name.is_empty()).then_some(name),
                arguments_json,
                authoritative: true,
            }));
        }
        if !response.text.is_empty() {
            events.push(Ok(CompletionStreamEvent::TextDelta {
                provider_id: response.provider_id.clone(),
                model: response.model.clone(),
                delta: response.text,
            }));
        }
        events.push(Ok(CompletionStreamEvent::Completed {
            provider_id: response.provider_id,
            model: response.model,
            finish_reason: response.finish_reason,
            usage: response.usage,
            provider_metadata: response.provider_metadata,
            end_turn: None,
        }));
        Ok(Box::pin(stream::iter(events)))
    }

    /// Executes a streaming completion request targeting an explicit adapter.
    async fn complete_stream_for_adapter(
        &self,
        adapter_id: Option<&AdapterId>,
        request: CompletionRequest,
    ) -> Result<
        std::pin::Pin<Box<dyn Stream<Item = Result<CompletionStreamEvent, ProviderError>> + Send>>,
        ProviderError,
    > {
        let _ = adapter_id;
        self.complete_stream(request).await
    }
}

#[async_trait]
/// Model runtime that forwards to a target runtime.
pub trait ForwardingModelRuntime: Send + Sync {
    /// Returns the wrapped target `ModelRuntime`.
    fn target(&self) -> &dyn ModelRuntime;

    /// Hook to mutate a `CompletionRequest` before forwarding it to `target()`.
    fn prepare_request(&self, adapter_id: Option<&AdapterId>, request: &mut CompletionRequest) {
        let _ = adapter_id;
        let _ = request;
    }

    /// Hook to transform a `CompletionResponse` returned by `target()`.
    fn rewrite_response(
        &self,
        adapter_id: Option<&AdapterId>,
        response: CompletionResponse,
    ) -> CompletionResponse {
        let _ = adapter_id;
        response
    }

    /// Hook to wrap or transform a `CompletionEventStream` returned by `target()`.
    fn rewrite_stream(
        &self,
        adapter_id: Option<&AdapterId>,
        stream: CompletionEventStream,
    ) -> CompletionEventStream {
        let _ = adapter_id;
        stream
    }

    /// Prepares `request`, forwards `complete_for_adapter` to `target()`, and rewrites the response.
    async fn forward_complete(
        &self,
        adapter_id: Option<&AdapterId>,
        mut request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        self.prepare_request(adapter_id, &mut request);
        let response = self
            .target()
            .complete_for_adapter(adapter_id, request)
            .await?;
        Ok(self.rewrite_response(adapter_id, response))
    }

    /// Prepares `request` and forwards `compact_conversation_for_adapter` to `target()`.
    async fn forward_compact_conversation(
        &self,
        adapter_id: Option<&AdapterId>,
        mut request: CompletionRequest,
    ) -> Result<Option<ProviderCompactionOutput>, ProviderError> {
        self.prepare_request(adapter_id, &mut request);
        self.target()
            .compact_conversation_for_adapter(adapter_id, request)
            .await
    }

    /// Prepares `request`, forwards `complete_stream_for_adapter` to `target()`, and rewrites the stream.
    async fn forward_complete_stream(
        &self,
        adapter_id: Option<&AdapterId>,
        mut request: CompletionRequest,
    ) -> Result<CompletionEventStream, ProviderError> {
        self.prepare_request(adapter_id, &mut request);
        let stream = self
            .target()
            .complete_stream_for_adapter(adapter_id, request)
            .await?;
        Ok(self.rewrite_stream(adapter_id, stream))
    }
}

/// Rewrites the `provider_id` field of a `CompletionStreamEvent` to `provider_id`.
pub fn remap_stream_event_provider_id(
    provider_id: &ProviderId,
    event: CompletionStreamEvent,
) -> CompletionStreamEvent {
    match event {
        CompletionStreamEvent::TextDelta { model, delta, .. } => CompletionStreamEvent::TextDelta {
            provider_id: provider_id.clone(),
            model,
            delta,
        },
        CompletionStreamEvent::ThinkingDelta { model, delta, .. } => {
            CompletionStreamEvent::ThinkingDelta {
                provider_id: provider_id.clone(),
                model,
                delta,
            }
        }
        CompletionStreamEvent::ToolCallDelta {
            model,
            stream_key,
            id,
            name,
            arguments_delta,
            ..
        } => CompletionStreamEvent::ToolCallDelta {
            provider_id: provider_id.clone(),
            model,
            stream_key,
            id,
            name,
            arguments_delta,
        },
        CompletionStreamEvent::ToolCallSnapshot {
            model,
            stream_key,
            id,
            name,
            arguments_json,
            authoritative,
            ..
        } => CompletionStreamEvent::ToolCallSnapshot {
            provider_id: provider_id.clone(),
            model,
            stream_key,
            id,
            name,
            arguments_json,
            authoritative,
        },
        CompletionStreamEvent::ProviderNativeToolCallStarted {
            model,
            stream_key,
            id,
            invocation,
            title,
            raw,
            ..
        } => CompletionStreamEvent::ProviderNativeToolCallStarted {
            provider_id: provider_id.clone(),
            model,
            stream_key,
            id,
            invocation,
            title,
            raw,
        },
        CompletionStreamEvent::ProviderNativeToolCallCompleted {
            model,
            stream_key,
            id,
            invocation,
            title,
            summary,
            failure,
            output_text,
            blocks,
            details,
            raw,
            ..
        } => CompletionStreamEvent::ProviderNativeToolCallCompleted {
            provider_id: provider_id.clone(),
            model,
            stream_key,
            id,
            invocation,
            title,
            summary,
            failure,
            output_text,
            blocks,
            details,
            raw,
        },
        CompletionStreamEvent::Completed {
            model,
            finish_reason,
            usage,
            provider_metadata,
            end_turn,
            ..
        } => CompletionStreamEvent::Completed {
            provider_id: provider_id.clone(),
            model,
            finish_reason,
            usage,
            provider_metadata,
            end_turn,
        },
        CompletionStreamEvent::ProviderRetryStarted { model, .. } => {
            CompletionStreamEvent::ProviderRetryStarted {
                provider_id: provider_id.clone(),
                model,
            }
        }
        CompletionStreamEvent::ProviderRetry {
            model,
            message,
            retry_index,
            attempt,
            max_retries,
            delay_ms,
            ..
        } => CompletionStreamEvent::ProviderRetry {
            provider_id: provider_id.clone(),
            model,
            message,
            retry_index,
            attempt,
            max_retries,
            delay_ms,
        },
    }
}

/// Rewrites both `provider_id` and `model` fields of a `CompletionStreamEvent`.
pub fn remap_stream_event_provider_and_model(
    provider_id: &ProviderId,
    model: &ModelId,
    event: CompletionStreamEvent,
) -> CompletionStreamEvent {
    match event {
        CompletionStreamEvent::TextDelta { delta, .. } => CompletionStreamEvent::TextDelta {
            provider_id: provider_id.clone(),
            model: model.clone(),
            delta,
        },
        CompletionStreamEvent::ThinkingDelta { delta, .. } => {
            CompletionStreamEvent::ThinkingDelta {
                provider_id: provider_id.clone(),
                model: model.clone(),
                delta,
            }
        }
        CompletionStreamEvent::ToolCallDelta {
            stream_key,
            id,
            name,
            arguments_delta,
            ..
        } => CompletionStreamEvent::ToolCallDelta {
            provider_id: provider_id.clone(),
            model: model.clone(),
            stream_key,
            id,
            name,
            arguments_delta,
        },
        CompletionStreamEvent::ToolCallSnapshot {
            stream_key,
            id,
            name,
            arguments_json,
            authoritative,
            ..
        } => CompletionStreamEvent::ToolCallSnapshot {
            provider_id: provider_id.clone(),
            model: model.clone(),
            stream_key,
            id,
            name,
            arguments_json,
            authoritative,
        },
        CompletionStreamEvent::ProviderNativeToolCallStarted {
            stream_key,
            id,
            invocation,
            title,
            raw,
            ..
        } => CompletionStreamEvent::ProviderNativeToolCallStarted {
            provider_id: provider_id.clone(),
            model: model.clone(),
            stream_key,
            id,
            invocation,
            title,
            raw,
        },
        CompletionStreamEvent::ProviderNativeToolCallCompleted {
            stream_key,
            id,
            invocation,
            title,
            summary,
            failure,
            output_text,
            blocks,
            details,
            raw,
            ..
        } => CompletionStreamEvent::ProviderNativeToolCallCompleted {
            provider_id: provider_id.clone(),
            model: model.clone(),
            stream_key,
            id,
            invocation,
            title,
            summary,
            failure,
            output_text,
            blocks,
            details,
            raw,
        },
        CompletionStreamEvent::Completed {
            finish_reason,
            usage,
            provider_metadata,
            end_turn,
            ..
        } => CompletionStreamEvent::Completed {
            provider_id: provider_id.clone(),
            model: model.clone(),
            finish_reason,
            usage,
            provider_metadata,
            end_turn,
        },
        CompletionStreamEvent::ProviderRetryStarted { .. } => {
            CompletionStreamEvent::ProviderRetryStarted {
                provider_id: provider_id.clone(),
                model: model.clone(),
            }
        }
        CompletionStreamEvent::ProviderRetry {
            message,
            retry_index,
            attempt,
            max_retries,
            delay_ms,
            ..
        } => CompletionStreamEvent::ProviderRetry {
            provider_id: provider_id.clone(),
            model: model.clone(),
            message,
            retry_index,
            attempt,
            max_retries,
            delay_ms,
        },
    }
}
