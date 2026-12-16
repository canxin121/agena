use agena_domain::Model;
use agena_provider::{CapabilityFamily, ProviderCompactionOutput, StreamResumePolicy};
use futures_util::StreamExt;

use super::openai_requests::image_output_format;
use super::openai_setup::OpenAiEndpoint;
use super::openai_stream::{ResponsesStreamEvent, ResponsesStreamReducer};
use super::{
    CHAT_COMPLETIONS_ADAPTER_KIND, CapabilitySupport, CompletionFinishReason, CompletionRequest,
    CompletionResponse, CompletionStreamEvent, ModelCapabilities, ModelId, ModelRuntime,
    OpenAiChatCompletionsAdapter, OpenAiCodexCatalogMetadata, OpenAiInputContent,
    OpenAiInputMessage, OpenAiListedModel, OpenAiProfile, OpenAiResponsesAdapter,
    OpenAiResponsesBackend, OpenAiResponsesCompactRequest, OpenAiResponsesCompactResponse,
    OpenAiResponsesInputItem, OpenAiResponsesRequest, OpenAiResponsesResponse, OpenAiTransport,
    ProviderError, ProviderId, ProviderImageCapabilities, ProviderImageOperation,
    ProviderImageRequest, ProviderImageResponse, RESPONSES_ADAPTER_KIND, RequestHeaderContext,
    Stream, async_trait, openai_image_artifact, parse_model_page, sse, utils,
};
use agena_provider::CompletionToolCall;

impl OpenAiTransport {
    pub(super) fn runtime_model_capabilities(&self, model: &ModelId) -> ModelCapabilities {
        let mut capabilities = agena_provider::default_capability_registry()
            .capabilities_for_family(self.capability_family, model.as_ref());
        if self.is_dashscope_reasoning_model(model) {
            capabilities.reasoning = CapabilitySupport::Supported;
        }
        capabilities
    }

    fn prompt_cache_fields(&self, protocol: &'static str) -> Vec<(&'static str, String)> {
        let mut fields = vec![
            ("auth_scope", self.api_key.prompt_cache_scope()),
            ("backend", self.backend_key().to_owned()),
            (
                "request_rules",
                agena_provider::PromptCacheShape::json_field_value(&self.rules),
            ),
            ("base_url", self.base_url.clone()),
            ("protocol", protocol.to_owned()),
            ("auth_header", self.auth_header.clone()),
            (
                "profile",
                match self.profile {
                    OpenAiProfile::Standard => "standard",
                    OpenAiProfile::GithubCopilot => "github_copilot",
                }
                .to_owned(),
            ),
            (
                "capability_family",
                match self.capability_family {
                    CapabilityFamily::OpenAi => "openai",
                    CapabilityFamily::OpenAiCompatible => "openai_compatible",
                    CapabilityFamily::Anthropic => "anthropic",
                    CapabilityFamily::Gemini => "gemini",
                    CapabilityFamily::Bedrock => "bedrock",
                    CapabilityFamily::Gitlab => "gitlab",
                }
                .to_owned(),
            ),
            (
                "supports_top_level_prompt_cache",
                self.supports_top_level_prompt_cache().to_string(),
            ),
            (
                "extra_headers",
                agena_provider::PromptCacheShape::json_field_value(
                    &utils::prompt_cache_header_entries(&self.extra_headers),
                ),
            ),
        ];
        if let Some(models_url) = self.models_url.as_deref() {
            fields.push(("models_url", models_url.to_owned()));
        }
        if let Some(auth_scheme) = self.auth_scheme.as_deref() {
            fields.push(("auth_scheme", auth_scheme.to_owned()));
        }
        fields
    }

    async fn fetch_model_catalog(
        &self,
        adapter_kind: &'static str,
    ) -> Result<Vec<OpenAiListedModel>, ProviderError> {
        let mut pagination = None;
        let mut next = None;
        let mut models = Vec::new();
        loop {
            let (response, endpoint) = self
                .send_openai_request(
                    adapter_kind,
                    "list_models",
                    OpenAiEndpoint::Models(next.as_deref()),
                    None,
                    RequestHeaderContext::none(),
                    false,
                )
                .await?;
            let pagination = match &mut pagination {
                Some(pagination) => pagination,
                entry => entry.insert(crate::provider::model_pagination::ModelPagination::new(
                    &endpoint,
                )?),
            };
            let mut page: serde_json::Value =
                utils::parse_json_response_logged(&self.id, adapter_kind, "list_models", response)
                    .await?;
            // The shared cursor helper keys catalog entries by id. Codex
            // exposes that identity as slug, and display names can repeat.
            if page.get("data").is_none()
                && let Some(codex_models) = page
                    .get_mut("models")
                    .and_then(serde_json::Value::as_array_mut)
            {
                for model in codex_models
                    .iter_mut()
                    .filter_map(serde_json::Value::as_object_mut)
                {
                    if let Some(slug) = model.get("slug").cloned() {
                        model.insert("id".to_owned(), slug);
                    }
                }
            }
            next = pagination.next_page(&mut page)?;
            models.extend(parse_model_page(
                &self.id,
                self.models_url.as_deref(),
                self.rules.model_list_format,
                page,
            )?);
            if next.is_none() {
                return Ok(models);
            }
        }
    }

    async fn list_models_for_protocol(
        &self,
        adapter_kind: &'static str,
    ) -> Result<Vec<Model>, ProviderError> {
        if let Some(models) = crate::provider::authenticated::plugin_models(
            &self.api_key,
            adapter_kind,
            &self.base_url,
            &self.protocol_path,
        )
        .await?
        {
            return Ok(models);
        }
        Ok(self
            .fetch_model_catalog(adapter_kind)
            .await?
            .into_iter()
            .filter_map(|model| self.provider_model_from_listed_model(model))
            .collect())
    }
}

impl OpenAiResponsesAdapter {
    async fn complete_by_aggregating_stream(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        let fallback_model = request.model.clone();
        let mut hosted_tools = Vec::new();
        let stream = self.complete_stream(request).await?.map(|event| {
            let event = event?;
            if matches!(
                event,
                CompletionStreamEvent::ProviderNativeToolCallCompleted { .. }
            ) {
                hosted_tools.push(serde_json::to_value(&event)?);
            }
            Ok(event)
        });
        let mut completion =
            utils::aggregate_stream(self.id.as_str(), fallback_model, stream).await?;
        completion.provider_metadata =
            metadata_with_hosted_tools(completion.provider_metadata.take(), hosted_tools);
        Ok(completion)
    }

    /// List ChatGPT Codex models with the original catalog visibility and context budget.
    pub async fn list_codex_models(
        &self,
    ) -> Result<Vec<(Model, OpenAiCodexCatalogMetadata)>, ProviderError> {
        if self.backend != OpenAiResponsesBackend::ChatgptCodex {
            return Err(ProviderError::Config(
                "Codex model discovery requires the ChatGPT Codex backend".into(),
            ));
        }
        Ok(self
            .fetch_model_catalog(RESPONSES_ADAPTER_KIND)
            .await?
            .into_iter()
            .filter_map(|model| {
                let OpenAiListedModel::Codex(codex) = &model else {
                    return None;
                };
                let catalog = codex.catalog.clone();
                self.provider_model_from_listed_model(model)
                    .map(|model| (model, catalog))
            })
            .collect())
    }
}

#[async_trait]
impl ModelRuntime for OpenAiResponsesAdapter {
    fn id(&self) -> &str {
        self.id.as_str()
    }

    fn default_model(&self) -> &ModelId {
        &self.default_model
    }

    fn capability_family(&self) -> Option<agena_provider::CapabilityFamily> {
        Some(self.capability_family)
    }

    fn validate_media_inputs_for_adapter(
        &self,
        _adapter_id: Option<&agena_domain::AdapterId>,
        _model: &ModelId,
        attachments: &[agena_domain::AttachmentItem],
    ) -> Result<(), ProviderError> {
        use agena_runtime_provider::provider::media_input::{self, MediaProtocol};
        media_input::validate(MediaProtocol::OpenAiResponses, attachments)
    }

    fn validate_provider_native_tools_request(
        &self,
        _adapter_id: Option<&agena_domain::AdapterId>,
        request: &CompletionRequest,
    ) -> Result<(), ProviderError> {
        self.validate_responses_native_tools(request)
    }

    fn image_capabilities(&self, _model: &ModelId) -> Option<ProviderImageCapabilities> {
        if self.rules.supports_hosted_tools == Some(false)
            || matches!(self.backend, OpenAiResponsesBackend::ChatgptCodex)
            || matches!(self.profile, OpenAiProfile::GithubCopilot)
        {
            return None;
        }
        Some(ProviderImageCapabilities {
            generate: true,
            edit: true,
            accepted_input_mime_types: vec![
                "image/png".to_owned(),
                "image/jpeg".to_owned(),
                "image/webp".to_owned(),
                "image/gif".to_owned(),
            ],
            max_input_bytes: Some(50 * 1024 * 1024),
            max_input_images: Some(16),
        })
    }

    fn model_capabilities_for_adapter(
        &self,
        adapter_id: Option<&agena_domain::AdapterId>,
        model: &ModelId,
    ) -> ModelCapabilities {
        let _ = adapter_id;
        self.runtime_model_capabilities(model)
    }

    fn stream_resume_policy(&self) -> StreamResumePolicy {
        // The Responses stream emits only reasoning/text deltas while it is
        // generating; the terminal response carries tool calls and metadata.
        // Replay matches those deltas by their concatenated content, so it
        // tolerates the different chunk boundaries third-party compatible
        // gateways produce when they restart an interrupted stream.
        StreamResumePolicy::ReplaySafePrefix
    }

    fn supports_prompt_continuation(&self, model: &ModelId) -> bool {
        let _ = model;
        // OpenAI-compatible backends frequently diverge on `previous_response_id`
        // semantics. Replaying the normalized transcript is slower but reliable.
        false
    }

    fn prompt_cache_shape(&self, _model: &ModelId) -> Option<agena_provider::PromptCacheShape> {
        let fields = self.prompt_cache_fields("responses");
        Some(agena_provider::PromptCacheShape::from_fields(
            self.id.as_str(),
            fields,
        ))
    }

    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        self.list_models_for_protocol(RESPONSES_ADAPTER_KIND).await
    }

    #[tracing::instrument(
        skip_all,
        fields(provider = tracing::field::Empty, model = %model)
    )]
    async fn execute_image(
        &self,
        model: &ModelId,
        request: ProviderImageRequest,
    ) -> Result<ProviderImageResponse, ProviderError> {
        tracing::Span::current().record("provider", tracing::field::display(self.id.as_str()));
        let capabilities = self.image_capabilities(model).ok_or_else(|| {
            ProviderError::Config(format!(
                "provider `{}` model `{model}` does not support direct image requests on this OpenAI Responses route",
                self.id
            ))
        })?;
        let wire_model = model.clone();
        let (body_json, image_format) = utils::prepare_request_with(move || {
            let prompt = request.prompt.trim();
            if prompt.is_empty() {
                return Err(ProviderError::Config(
                    "direct image request prompt must not be empty".to_owned(),
                ));
            }
            match request.operation {
                ProviderImageOperation::Generate if !request.inputs.is_empty() => {
                    return Err(ProviderError::Config(
                        "image generate requests must not contain edit inputs".to_owned(),
                    ));
                }
                ProviderImageOperation::Edit if request.inputs.is_empty() => {
                    return Err(ProviderError::Config(
                        "image edit requests require at least one input image".to_owned(),
                    ));
                }
                _ => {}
            }
            if request.inputs.len() > capabilities.max_input_images.unwrap_or(u32::MAX) as usize {
                return Err(ProviderError::Config(format!(
                    "direct image request contains {} inputs, exceeding the route limit of {}",
                    request.inputs.len(),
                    capabilities.max_input_images.unwrap_or(u32::MAX)
                )));
            }

            let mut content = vec![OpenAiInputContent::InputText {
                text: prompt.to_owned(),
            }];
            for (index, input) in request.inputs.iter().enumerate() {
                if !capabilities
                    .accepted_input_mime_types
                    .iter()
                    .any(|mime| mime == &input.mime)
                {
                    return Err(ProviderError::Config(format!(
                        "direct image input {index} uses unsupported MIME type `{}`",
                        input.mime
                    )));
                }
                if input.data_base64.trim().is_empty() {
                    return Err(ProviderError::Config(format!(
                        "direct image input {index} has an empty base64 payload"
                    )));
                }
                if capabilities
                    .max_input_bytes
                    .is_some_and(|limit| input.size_bytes > limit)
                {
                    return Err(ProviderError::Config(format!(
                        "direct image input {index} exceeds the route size limit"
                    )));
                }
                content.push(OpenAiInputContent::Image {
                    image_url: format!(
                        "data:{};base64,{}",
                        input.mime.trim(),
                        input.data_base64.trim()
                    ),
                });
            }

            let tool = OpenAiTransport::image_generation_tool_definition(&request.options)?;
            let image_format = image_output_format(&tool).map(ToOwned::to_owned);
            let body = OpenAiResponsesRequest {
                model: wire_model.to_string(),
                instructions: None,
                input: vec![OpenAiResponsesInputItem::Message(OpenAiInputMessage::new(
                    "user", content,
                ))],
                tools: vec![tool],
                // This is the key direct-execution invariant: the adapter forces
                // the only declared hosted tool in this request and returns its
                // terminal artifact from the same API call.
                tool_choice: Some("required".to_owned()),
                parallel_tool_calls: false,
                include: None,
                max_output_tokens: None,
                temperature: None,
                prompt_cache_key: None,
                previous_response_id: None,
                store: Some(false),
                stream: Some(false),
                top_p: None,
                reasoning: None,
                service_tier: None,
                text: None,
                client_metadata: None,
            };
            let body_json = utils::prepare_request_body_sync(&body, &Default::default())?;
            Ok((body_json, image_format))
        })
        .await?;
        let response: OpenAiResponsesResponse = self
            .send_json(
                "image.execute.responses",
                OpenAiEndpoint::Responses,
                &body_json,
                RequestHeaderContext::none(),
            )
            .await?;
        let adapter = self.clone();
        let wire_model = model.clone();
        utils::project_response_with(move || {
            response.validate_unary_status(&adapter.id)?;
            let mut artifacts = Vec::new();
            let mut revised_prompt = None;
            for item in response.output.into_iter().flatten() {
                if item.kind != "image_generation_call"
                    || !matches!(item.status.as_deref(), None | Some("completed"))
                {
                    continue;
                }
                let item = item.into_hosted_payload();
                if let Some(artifact) = openai_image_artifact(&item, image_format.as_deref()) {
                    if revised_prompt.is_none() {
                        revised_prompt = utils::normalize_optional_text(
                            item.get("revised_prompt")
                                .and_then(serde_json::Value::as_str)
                                .map(ToOwned::to_owned),
                        );
                    }
                    artifacts.push(artifact);
                }
            }
            if artifacts.is_empty() {
                return Err(ProviderError::Provider(format!(
                    "{} direct image response contained no completed image_generation_call result",
                    adapter.id
                )));
            }
            let response_model = response
                .model
                .and_then(|model| ModelId::try_new(model).ok())
                .unwrap_or(wire_model);
            Ok(ProviderImageResponse {
                provider_id: ProviderId::new(adapter.id.as_str()),
                model: response_model,
                revised_prompt,
                artifacts,
                usage: OpenAiTransport::map_usage(response.usage),
            })
        })
        .await
    }

    #[tracing::instrument(
        skip_all,
        fields(provider = tracing::field::Empty, model = %request.model)
    )]
    async fn complete(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        tracing::Span::current().record("provider", tracing::field::display(self.id.as_str()));
        if self.force_stream() {
            return self.complete_by_aggregating_stream(request).await;
        }
        let mut request = request;
        let mut strip_reasoning_content = false;
        let (response, image_format) = loop {
            let adapter = self.clone();
            let (next_request, body, image_format, has_plaintext_reasoning) =
                utils::prepare_request_with(move || {
                    let (body, image_format, has_plaintext_reasoning) = adapter
                        .prepare_responses_request_tracked(
                            &request,
                            false,
                            strip_reasoning_content,
                        )?;
                    Ok((request, body, image_format, has_plaintext_reasoning))
                })
                .await?;
            request = next_request;
            match self
                .send_json(
                    "complete.responses",
                    OpenAiEndpoint::Responses,
                    &body,
                    RequestHeaderContext::from_request(&request, self.profile),
                )
                .await
            {
                Ok(response) => break (response, image_format),
                Err(error)
                    if !strip_reasoning_content
                        && OpenAiTransport::should_retry_without_plaintext_reasoning(
                            &error,
                            has_plaintext_reasoning,
                        ) =>
                {
                    strip_reasoning_content = true;
                }
                Err(error) => return Err(error),
            }
        };
        let provider_id = ProviderId::new(&self.id);
        let model = request.model.clone();
        let (completion, terminal_output) = utils::project_response_with(move || {
            project_unary_response(provider_id, model, response, image_format)
        })
        .await?;

        // Some compatible gateways return a successful envelope with no
        // usable result for stream=false. Retry through the streaming route.
        if !terminal_output
            && (completion.finish_reason.is_none()
                || completion.finish_reason == Some(CompletionFinishReason::Stop))
        {
            return self.complete_by_aggregating_stream(request).await;
        }
        Ok(completion)
    }

    async fn compact_conversation(
        &self,
        request: CompletionRequest,
    ) -> Result<Option<ProviderCompactionOutput>, ProviderError> {
        let model = request.model.clone();
        if !self.supports_compact() {
            return Ok(None);
        }

        let adapter = self.clone();
        let (request, body_json) = utils::prepare_request_with(move || {
            let (instructions, input) =
                adapter.responses_instructions_and_input(&request, false)?;
            let body = OpenAiResponsesCompactRequest {
                model: model.to_string(),
                instructions,
                input,
                prompt_cache_key: adapter.responses_cache_key(&request),
            };
            // Model speed overrides are shared with ordinary generation. Keep
            // only compact-supported cache/serving options; the runtime owns
            // the model, instructions, complete input and continuation boundary.
            let patch = request
                .request_override
                .body_patch
                .iter()
                .filter(|(key, _)| {
                    matches!(
                        key.as_str(),
                        "prompt_cache_key"
                            | "prompt_cache_options"
                            | "prompt_cache_retention"
                            | "service_tier"
                    )
                })
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect();
            let body_json = adapter.prepare_body(&body, &patch)?;
            Ok((request, body_json))
        })
        .await?;
        let response: OpenAiResponsesCompactResponse = self
            .send_json(
                "compact.responses",
                OpenAiEndpoint::Compact,
                &body_json,
                RequestHeaderContext::from_request(&request, self.profile),
            )
            .await?;
        response.into_compaction_output(&self.id).map(Some)
    }

    #[tracing::instrument(
        skip_all,
        fields(provider = tracing::field::Empty, model = %request.model)
    )]
    async fn complete_stream(
        &self,
        request: CompletionRequest,
    ) -> Result<
        std::pin::Pin<Box<dyn Stream<Item = Result<CompletionStreamEvent, ProviderError>> + Send>>,
        ProviderError,
    > {
        tracing::Span::current().record("provider", tracing::field::display(self.id.as_str()));
        let mut request = request;
        let mut strip_reasoning_content = false;
        let operation = "complete_stream.responses";
        let (response, image_format) = loop {
            let adapter = self.clone();
            let (next_request, body, image_format, has_plaintext_reasoning) =
                utils::prepare_request_with(move || {
                    let (body, image_format, has_plaintext_reasoning) = adapter
                        .prepare_responses_request_tracked(
                            &request,
                            true,
                            strip_reasoning_content,
                        )?;
                    Ok((request, body, image_format, has_plaintext_reasoning))
                })
                .await?;
            request = next_request;
            let (response, _) = self
                .send_openai_request(
                    RESPONSES_ADAPTER_KIND,
                    operation,
                    OpenAiEndpoint::Responses,
                    Some(&body),
                    RequestHeaderContext::from_request(&request, self.profile),
                    true,
                )
                .await?;
            if response.status().is_success() {
                break (response, image_format);
            }
            let error = utils::http_status_error_from_response_logged(
                &self.id,
                RESPONSES_ADAPTER_KIND,
                operation,
                response,
            )
            .await;
            if !strip_reasoning_content
                && OpenAiTransport::should_retry_without_plaintext_reasoning(
                    &error,
                    has_plaintext_reasoning,
                )
            {
                strip_reasoning_content = true;
                continue;
            }
            return Err(error);
        };

        if self.should_require_sse_content_type() {
            utils::ensure_response_content_type(&self.id, &response, "text/event-stream")?;
        }
        utils::adapter_log_http_response_open(
            &self.id,
            RESPONSES_ADAPTER_KIND,
            operation,
            response.status(),
            response.headers(),
        );
        let provider_name = self.id.clone();
        let mut frames = sse::typed_json_events::<ResponsesStreamEvent>(
            response,
            Some(sse::StreamTrace {
                provider_id: provider_name.clone(),
                adapter_kind: RESPONSES_ADAPTER_KIND.to_owned(),
                operation: operation.to_owned(),
            }),
        );
        let provider_id = ProviderId::new(&provider_name);
        let model = request.model;
        let stream = async_stream::try_stream! {
            let mut reducer = ResponsesStreamReducer::new(provider_id, model, image_format);
            let mut events = Vec::new();
            while let Some(frame) = frames.next().await {
                let frame = frame.map_err(|error| utils::json_stream_error(&provider_name, error))?;
                let sse::JsonEventPayload::Event(event) = frame.data else { break };
                let terminal = reducer.apply(event, frame.event, &mut events)?;
                for event in events.drain(..) {
                    yield event;
                }
                if terminal {
                    return;
                }
            }
            utils::require_terminal_stream_event(&provider_name, "responses", false)?;
        };
        Ok(Box::pin(stream))
    }
}

fn project_unary_response(
    provider_id: ProviderId,
    model: ModelId,
    response: OpenAiResponsesResponse,
    image_format: Option<String>,
) -> Result<(CompletionResponse, bool), ProviderError> {
    let mut reducer = ResponsesStreamReducer::new(provider_id, model, image_format);
    let mut events = Vec::new();
    reducer.project_unary(response, &mut events)?;
    let Some(CompletionStreamEvent::Completed {
        provider_id,
        model,
        finish_reason,
        usage,
        provider_metadata,
        ..
    }) = events.pop()
    else {
        return Err(ProviderError::Internal(
            "OpenAI unary projection did not finish".into(),
        ));
    };

    let mut text = String::new();
    let mut reasoning = String::new();
    let mut tool_calls = Vec::new();
    let mut hosted_tools = Vec::new();
    for event in events {
        match event {
            CompletionStreamEvent::TextDelta { delta, .. } => text.push_str(&delta),
            CompletionStreamEvent::ThinkingDelta { delta, .. } => reasoning.push_str(&delta),
            CompletionStreamEvent::ToolCallSnapshot {
                id: Some(id),
                name: Some(name),
                arguments_json,
                ..
            } => {
                tool_calls.push(CompletionToolCall::Function {
                    id,
                    name,
                    arguments_json,
                });
            }
            CompletionStreamEvent::ProviderNativeToolCallCompleted { .. } => {
                hosted_tools.push(serde_json::to_value(event)?);
            }
            _ => {}
        }
    }
    let terminal_output = !text.trim().is_empty()
        || !reasoning.is_empty()
        || !tool_calls.is_empty()
        || !hosted_tools.is_empty()
        || provider_metadata
            .as_ref()
            .is_some_and(|metadata| metadata.get("openai_reasoning_items").is_some());
    Ok((
        CompletionResponse {
            provider_id,
            model,
            text,
            reasoning_text: (!reasoning.is_empty()).then_some(reasoning),
            finish_reason,
            tool_calls,
            usage,
            provider_metadata: metadata_with_hosted_tools(provider_metadata, hosted_tools),
        },
        terminal_output,
    ))
}

fn metadata_with_hosted_tools(
    metadata: Option<serde_json::Value>,
    hosted_tools: Vec<serde_json::Value>,
) -> Option<serde_json::Value> {
    if hosted_tools.is_empty() {
        return metadata;
    }
    utils::merge_provider_metadata(
        metadata,
        Some(serde_json::Value::Object(serde_json::Map::from_iter([(
            "openai_hosted_tool_results".to_owned(),
            serde_json::Value::Array(hosted_tools),
        )]))),
    )
}

#[async_trait]
impl ModelRuntime for OpenAiChatCompletionsAdapter {
    fn id(&self) -> &str {
        self.id.as_str()
    }

    fn default_model(&self) -> &ModelId {
        &self.default_model
    }

    fn capability_family(&self) -> Option<CapabilityFamily> {
        Some(self.capability_family)
    }

    fn validate_media_inputs_for_adapter(
        &self,
        _adapter_id: Option<&agena_domain::AdapterId>,
        _model: &ModelId,
        attachments: &[agena_domain::AttachmentItem],
    ) -> Result<(), ProviderError> {
        use agena_runtime_provider::provider::media_input::{self, MediaProtocol};
        media_input::validate(MediaProtocol::OpenAiChat, attachments)
    }

    fn validate_provider_native_tools_request(
        &self,
        _adapter_id: Option<&agena_domain::AdapterId>,
        request: &CompletionRequest,
    ) -> Result<(), ProviderError> {
        self.validate_chat_native_tools(request)
    }

    fn model_capabilities_for_adapter(
        &self,
        _adapter_id: Option<&agena_domain::AdapterId>,
        model: &ModelId,
    ) -> ModelCapabilities {
        self.runtime_model_capabilities(model)
    }

    fn stream_resume_policy(&self) -> StreamResumePolicy {
        // See the OpenAiResponsesAdapter note: replay-safe prefix resume only
        // holds for the deterministic official endpoint, not third-party
        // OpenAI-compatible gateways.
        if self.is_official_openai_endpoint() {
            StreamResumePolicy::ReplaySafePrefix
        } else {
            StreamResumePolicy::Disabled
        }
    }

    fn supports_prompt_continuation(&self, _model: &ModelId) -> bool {
        false
    }

    fn prompt_cache_shape(&self, _model: &ModelId) -> Option<agena_provider::PromptCacheShape> {
        Some(agena_provider::PromptCacheShape::from_fields(
            self.id.as_str(),
            self.prompt_cache_fields("chat_completions"),
        ))
    }

    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        self.list_models_for_protocol(CHAT_COMPLETIONS_ADAPTER_KIND)
            .await
    }

    async fn complete(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        if self.force_stream() {
            let model = request.model.clone();
            let stream = self.complete_stream_with_chat_api(request).await?;
            return utils::aggregate_stream(&self.id, model, stream).await;
        }
        self.complete_with_chat_api(request).await
    }

    async fn complete_stream(
        &self,
        request: CompletionRequest,
    ) -> Result<
        std::pin::Pin<Box<dyn Stream<Item = Result<CompletionStreamEvent, ProviderError>> + Send>>,
        ProviderError,
    > {
        self.complete_stream_with_chat_api(request).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn responses_adapter_uses_prefix_replay_on_compatible_gateways() {
        let adapter = OpenAiResponsesAdapter::new_managed_with_options(
            "fixture",
            reqwest::Client::new(),
            crate::test_support::api_key("token"),
            "https://gateway.example.test/provider/v1",
            "deepseek/deepseek-v4.1-flash",
            super::super::OpenAiResponsesAdapterOptions {
                backend: OpenAiResponsesBackend::Api,
                capability_family: CapabilityFamily::OpenAiCompatible,
                ..Default::default()
            },
        );
        assert_eq!(
            adapter.stream_resume_policy(),
            StreamResumePolicy::ReplaySafePrefix
        );
    }

    #[test]
    fn unary_hosted_output_counts_as_terminal_and_retains_result() {
        let response = serde_json::from_value(json!({
            "model":"   ",
            "status":"completed",
            "output":[{"type":"image_generation_call","id":"ig_fixture","status":"completed","result":"AAAA"}],
        })).unwrap();
        let (response, terminal_output) = project_unary_response(
            ProviderId::new("fixture"),
            ModelId::new("requested-model"),
            response,
            Some("jpeg".into()),
        )
        .unwrap();
        assert!(terminal_output);
        assert_eq!(response.model.as_ref(), "requested-model");
        assert_eq!(response.finish_reason, Some(CompletionFinishReason::Stop));
        let metadata = response.provider_metadata.unwrap();
        assert_eq!(
            metadata["openai_hosted_tool_results"][0]["blocks"][0]["artifact"]["mime"],
            "image/jpeg"
        );
    }
}
