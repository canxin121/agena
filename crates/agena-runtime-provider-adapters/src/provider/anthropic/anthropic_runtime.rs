use agena_domain::{AttachmentItem, Model, ModelCapabilities, ProviderId};
use agena_provider::{CapabilityFamily, CompletionRequest, StreamResumePolicy};
use async_trait::async_trait;

use super::{
    ADAPTER_KIND, AnthropicAdapter, AnthropicProfile, CompletionResponse, ModelId, ModelRuntime,
    ProviderError,
    anthropic_response::{MessagesResponse, normalize_response},
    anthropic_stream::{MessagesStream, STREAM_OPERATION, messages_stream},
    utils,
};

#[async_trait]
impl ModelRuntime for AnthropicAdapter {
    fn id(&self) -> &str {
        &self.id
    }

    fn default_model(&self) -> &ModelId {
        &self.default_model
    }

    fn capability_family(&self) -> Option<CapabilityFamily> {
        Some(self.capability_family)
    }

    fn model_capabilities(&self, model: &ModelId) -> ModelCapabilities {
        self.effective_capabilities(model)
    }

    fn validate_media_inputs_for_adapter(
        &self,
        _adapter_id: Option<&agena_domain::AdapterId>,
        _model: &ModelId,
        attachments: &[AttachmentItem],
    ) -> Result<(), ProviderError> {
        self.validate_media(attachments)
    }

    fn validate_provider_native_tools_request(
        &self,
        _adapter_id: Option<&agena_domain::AdapterId>,
        request: &CompletionRequest,
    ) -> Result<(), ProviderError> {
        Self::validate_native_tools(request)
    }

    fn stream_resume_policy(&self) -> StreamResumePolicy {
        StreamResumePolicy::ReplaySafePrefix
    }

    fn prompt_cache_shape(&self, _model: &ModelId) -> Option<agena_provider::PromptCacheShape> {
        let headers = self
            .extra_headers
            .iter()
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect();
        let mut fields = vec![
            ("auth_scope", self.api_key.prompt_cache_scope()),
            ("base_url", self.base_url.clone()),
            (
                "request_rules",
                agena_provider::PromptCacheShape::json_field_value(&self.rules),
            ),
            (
                "profile",
                match self.profile {
                    AnthropicProfile::Standard => "standard",
                    AnthropicProfile::GithubCopilot => "github_copilot",
                }
                .to_owned(),
            ),
            ("auth_header", self.auth_header.clone()),
            (
                "eager_input_streaming",
                self.supports_eager_input_streaming().to_string(),
            ),
            (
                "extra_headers",
                agena_provider::PromptCacheShape::json_field_value(
                    &utils::prompt_cache_header_entries(&headers),
                ),
            ),
        ];
        if let Some(models_url) = &self.models_url {
            fields.push(("models_url", models_url.clone()));
        }
        if let Some(messages_url) = &self.messages_url {
            fields.push(("messages_url", messages_url.clone()));
        }
        if let Some(auth_scheme) = &self.auth_scheme {
            fields.push(("auth_scheme", auth_scheme.clone()));
        }
        Some(agena_provider::PromptCacheShape::from_fields(
            &self.id, fields,
        ))
    }

    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        self.discover_models().await
    }

    #[tracing::instrument(skip_all, fields(provider = %self.id, model = %request.model))]
    async fn complete(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        const OPERATION: &str = "complete.messages";
        let adapter = self.clone();
        let prepared =
            utils::prepare_request_with(move || adapter.build_messages_request(request, false))
                .await?;
        let response = self
            .post_messages(OPERATION, &prepared.headers, &prepared.body)
            .await?;
        let response: MessagesResponse =
            utils::parse_json_response_logged(&self.id, ADAPTER_KIND, OPERATION, response).await?;
        let provider = ProviderId::new(self.id.as_str());
        utils::project_response_with(move || {
            normalize_response(response, provider, prepared.model, prepared.response)
        })
        .await
    }

    #[tracing::instrument(skip_all, fields(provider = %self.id, model = %request.model))]
    async fn complete_stream(
        &self,
        request: CompletionRequest,
    ) -> Result<MessagesStream, ProviderError> {
        let adapter = self.clone();
        let prepared =
            utils::prepare_request_with(move || adapter.build_messages_request(request, true))
                .await?;
        let response = self
            .post_messages(STREAM_OPERATION, &prepared.headers, &prepared.body)
            .await?;
        if !response.status().is_success() {
            return Err(utils::http_status_error_from_response_logged(
                &self.id,
                ADAPTER_KIND,
                STREAM_OPERATION,
                response,
            )
            .await);
        }
        utils::ensure_response_content_type(&self.id, &response, "text/event-stream")?;
        utils::adapter_log_http_response_open(
            &self.id,
            ADAPTER_KIND,
            STREAM_OPERATION,
            response.status(),
            response.headers(),
        );
        Ok(messages_stream(
            response,
            ProviderId::new(self.id.as_str()),
            prepared.model,
            prepared.response,
        ))
    }
}
