use agena_domain::{AttachmentItem, Model, ModelCapabilities, ModelId};
use agena_provider::{
    AuthResolveReason, CapabilityFamily, CompletionFinishReason, CompletionRequest,
    CompletionResponse, PromptCacheShape, StreamResumePolicy,
};
#[cfg(test)]
use agena_provider_bedrock_auth::AwsCredentials as Credentials;
use agena_runtime_provider::provider::{
    core::CompletionEventStream,
    media_input::{MediaProtocol, validate},
};
use async_trait::async_trait;
use std::{
    collections::BTreeMap,
    sync::{Arc, RwLock},
};

use crate::{
    ProviderError,
    provider::{ManagedCredential, ModelRuntime},
};

mod anthropic;
mod bedrock_adapter;
mod chat;
mod converse;
mod discovery;
mod errors;
mod native_stream;

#[cfg(test)]
mod tests;

const PROVIDER_ID: &str = "amazon-bedrock";
const JSON_CONTENT_TYPE: &str = "application/json";
const EVENTSTREAM_CONTENT_TYPE: &str = "application/vnd.amazon.eventstream";
const ADAPTER_KIND: &str = "amazon_bedrock";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum BedrockRoute {
    Converse,
    InvokeAnthropic,
    ChatCompletions,
}

impl BedrockRoute {
    fn as_str(self) -> &'static str {
        match self {
            Self::Converse => "converse",
            Self::InvokeAnthropic => "invoke_anthropic",
            Self::ChatCompletions => "chat_completions",
        }
    }
}

/// Adapter for Amazon Bedrock.
#[derive(Clone)]
pub struct AmazonBedrockAdapter {
    client: reqwest::Client,
    base_url: String,
    default_model: ModelId,
    region: String,
    credential: ManagedCredential,
    capability_family: CapabilityFamily,
    static_aws_credentials: bool,
    models_url: Option<String>,
    extra_headers: BTreeMap<String, String>,
    inventory: Arc<RwLock<discovery::BedrockModelInventory>>,
}

#[derive(Clone)]
/// Options for the Bedrock runtime and inventory endpoints.
pub struct AmazonBedrockAdapterOptions {
    pub region: String,
    pub capability_family: CapabilityFamily,
    pub static_aws_credentials: bool,
    pub models_url: Option<String>,
    pub extra_headers: BTreeMap<String, String>,
}

impl Default for AmazonBedrockAdapterOptions {
    fn default() -> Self {
        Self {
            region: "us-east-1".into(),
            capability_family: CapabilityFamily::Bedrock,
            static_aws_credentials: false,
            models_url: None,
            extra_headers: BTreeMap::new(),
        }
    }
}

#[async_trait]
impl ModelRuntime for AmazonBedrockAdapter {
    fn id(&self) -> &str {
        PROVIDER_ID
    }

    fn default_model(&self) -> &ModelId {
        &self.default_model
    }

    fn capability_family(&self) -> Option<CapabilityFamily> {
        Some(self.capability_family)
    }

    fn model_capabilities(&self, model: &ModelId) -> ModelCapabilities {
        self.discovered_capabilities(model)
            .unwrap_or_else(|| discovery::bedrock_model_capabilities(model.as_ref()))
    }

    fn validate_media_inputs_for_adapter(
        &self,
        _: Option<&agena_domain::AdapterId>,
        model: &ModelId,
        attachments: &[AttachmentItem],
    ) -> Result<(), ProviderError> {
        match self.route(model.as_ref()) {
            BedrockRoute::Converse => converse::validate_media(attachments),
            BedrockRoute::InvokeAnthropic => {
                validate(MediaProtocol::Anthropic, attachments)?;
                anthropic::validate_image_sizes(attachments)
            }
            BedrockRoute::ChatCompletions => validate(MediaProtocol::OpenAiChat, attachments),
        }
    }

    fn stream_resume_policy(&self) -> StreamResumePolicy {
        StreamResumePolicy::ReplaySafePrefix
    }

    fn prompt_cache_shape(&self, model: &ModelId) -> Option<PromptCacheShape> {
        let route = self.route(model.as_ref());
        Some(PromptCacheShape::from_fields(
            PROVIDER_ID,
            [
                ("base_url", self.base_url.clone()),
                ("region", self.region.clone()),
                ("transport", route.as_str().to_owned()),
                ("auth_scope", self.credential.prompt_cache_scope()),
            ],
        ))
    }

    async fn list_models(&self) -> Result<Vec<Model>, ProviderError> {
        let auth = self
            .credential
            .resolve_auth(false, AuthResolveReason::Initial)
            .await?;
        let base = auth.endpoint_override.as_deref().unwrap_or(&self.base_url);
        if self.credential.descriptor().supports_model_discovery {
            return self
                .credential
                .discover_models(ADAPTER_KIND, Some(base))
                .await;
        }
        self.list_models_signed(auth.endpoint_override.as_deref())
            .await
    }

    async fn complete(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionResponse, ProviderError> {
        let auth = self
            .credential
            .resolve_auth(false, AuthResolveReason::Initial)
            .await?;
        match self.route_for(request.model.as_ref(), auth.endpoint_override.as_deref()) {
            BedrockRoute::Converse => self.complete_converse(request).await,
            BedrockRoute::InvokeAnthropic => self.complete_anthropic(request).await,
            BedrockRoute::ChatCompletions => self.complete_chat(request).await,
        }
    }

    async fn complete_stream(
        &self,
        request: CompletionRequest,
    ) -> Result<CompletionEventStream, ProviderError> {
        let auth = self
            .credential
            .resolve_auth(false, AuthResolveReason::Initial)
            .await?;
        match self.route_for(request.model.as_ref(), auth.endpoint_override.as_deref()) {
            BedrockRoute::Converse => self.complete_stream_converse(request).await,
            BedrockRoute::InvokeAnthropic => self.complete_stream_anthropic(request).await,
            BedrockRoute::ChatCompletions => self.complete_stream_chat(request).await,
        }
    }
}

fn bedrock_arn_resource(arn: &str) -> Option<(&str, &str)> {
    let mut fields = arn.splitn(6, ':');
    let prefix = fields.next()?;
    let partition = fields.next()?;
    let service = fields.next()?;
    if prefix != "arn" || !partition.starts_with("aws") || service != "bedrock" {
        return None;
    }
    let (kind, id) = fields.nth(2)?.split_once('/')?;
    (!id.is_empty()).then_some((kind, id))
}

fn strip_cross_region_prefix(model: &str) -> &str {
    const PREFIXES: &[&str] = &["global.", "us.", "eu.", "jp.", "apac.", "au."];
    PREFIXES
        .iter()
        .find_map(|prefix| model.strip_prefix(prefix))
        .unwrap_or(model)
}

fn foundation_model_id(model: &str) -> Option<&str> {
    if model.starts_with("arn:") {
        match bedrock_arn_resource(model)? {
            ("foundation-model" | "inference-profile", id) => Some(strip_cross_region_prefix(id)),
            _ => None,
        }
    } else {
        Some(strip_cross_region_prefix(model))
    }
}

fn is_native_anthropic_model(model: &str) -> bool {
    foundation_model_id(model).is_some_and(|id| {
        let id = id.to_ascii_lowercase();
        id.starts_with("anthropic.claude") || id.starts_with("claude-")
    })
}

fn bedrock_finish_reason(reason: Option<&str>) -> Option<CompletionFinishReason> {
    match reason.map(str::trim) {
        Some("stop_sequence") => Some(CompletionFinishReason::Stop),
        Some("guardrail_intervened" | "content_filtered") => {
            Some(CompletionFinishReason::ContentFilter)
        }
        reason => CompletionFinishReason::from_provider(reason),
    }
}
