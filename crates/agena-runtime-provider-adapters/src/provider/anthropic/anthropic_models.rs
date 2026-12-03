use agena_domain::{CapabilitySupport, Model, ModelCapabilities, ModelTokenLimits, ProviderId};
use agena_provider::{
    CopilotModelExtension, ModelListFormat, ProviderErrorKind, anthropic_model_rejects_sampling,
    default_capability_registry, normalize_anthropic_model_id,
};
use serde::Deserialize;
use serde_json::Value;

use super::{
    ADAPTER_KIND, AnthropicAdapter, AnthropicProfile, BTreeMap, HashMap, ModelId, ModelRuntime,
    PROVIDER_ID, ProviderError, utils,
};
use crate::provider::model_pagination::ModelPagination;

#[derive(Deserialize)]
struct ModelInfo {
    #[serde(default, alias = "model", alias = "slug")]
    id: String,
    display_name: Option<String>,
    name: Option<String>,
    max_input_tokens: Option<u64>,
    max_tokens: Option<u64>,
    capabilities: Option<ReportedCapabilities>,
}

#[derive(Deserialize, Default)]
struct ReportedCapabilities {
    text_input: Option<ReportedSupport>,
    #[serde(alias = "vision")]
    image_input: Option<ReportedSupport>,
    #[serde(alias = "document_input")]
    pdf_input: Option<ReportedSupport>,
    file_input: Option<ReportedSupport>,
    audio_input: Option<ReportedSupport>,
    video_input: Option<ReportedSupport>,
    #[serde(alias = "tool_calls")]
    tool_calling: Option<ReportedSupport>,
    streaming: Option<ReportedSupport>,
    #[serde(alias = "reasoning")]
    thinking: Option<ReportedSupport>,
    #[serde(alias = "structured_output")]
    structured_outputs: Option<ReportedSupport>,
    #[serde(alias = "temperature_supported")]
    temperature: Option<ReportedSupport>,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ReportedSupport {
    Details { supported: bool },
    Flag(bool),
}

impl ReportedCapabilities {
    fn into_capabilities(self) -> ModelCapabilities {
        fn support(value: Option<ReportedSupport>) -> CapabilitySupport {
            match value {
                Some(ReportedSupport::Details { supported } | ReportedSupport::Flag(supported)) => {
                    if supported {
                        CapabilitySupport::Supported
                    } else {
                        CapabilitySupport::Unsupported
                    }
                }
                None => CapabilitySupport::Unknown,
            }
        }

        ModelCapabilities {
            text_input: support(self.text_input),
            image_input: support(self.image_input),
            document_input: support(self.pdf_input),
            audio_input: support(self.audio_input),
            video_input: support(self.video_input),
            file_input: support(self.file_input),
            tool_calling: support(self.tool_calling),
            streaming: support(self.streaming),
            reasoning: support(self.thinking),
            structured_output: support(self.structured_outputs),
            temperature_supported: support(self.temperature),
        }
    }
}

impl AnthropicAdapter {
    pub(super) async fn discover_models(&self) -> Result<Vec<Model>, ProviderError> {
        if let Some(models) = crate::provider::authenticated::plugin_models(
            &self.api_key,
            ADAPTER_KIND,
            &self.base_url,
            &self.protocol_path,
        )
        .await?
        {
            *self
                .discovered_capabilities
                .write()
                .unwrap_or_else(|error| error.into_inner()) = models
                .iter()
                .map(|model| (model.id.clone(), model.capabilities.clone()))
                .collect();
            return Ok(models);
        }
        let mut next: Option<String> = None;
        let mut pagination = None;
        let mut models = Vec::new();
        let mut reported = HashMap::new();
        loop {
            let mut sent_endpoint = String::new();
            let response = self
                .send_authenticated(
                    "list_models",
                    reqwest::Method::GET,
                    &self.extra_headers,
                    None,
                    |endpoint_override| {
                        sent_endpoint = super::super::model_pagination::continuation(
                            self.models_endpoint(endpoint_override)?,
                            next.as_deref(),
                        )?;
                        Ok(sent_endpoint.clone())
                    },
                )
                .await?;
            let pagination = match &mut pagination {
                Some(pagination) => pagination,
                entry => entry.insert(ModelPagination::with_cursor_param(
                    &sent_endpoint,
                    "after_id",
                )?),
            };
            let mut page: Value =
                utils::parse_json_response_logged(&self.id, ADAPTER_KIND, "list_models", response)
                    .await?;
            next = pagination.next_page(&mut page)?;
            let items: Vec<&Value> = match self.rules.model_list_format {
                Some(ModelListFormat::ClineRecommended) => ["recommended", "free", "clinePass"]
                    .into_iter()
                    .filter_map(|key| page.get(key).and_then(Value::as_array))
                    .flatten()
                    .collect(),
                format => {
                    let models = match format {
                        Some(ModelListFormat::CodexModels) => {
                            page.get("models").and_then(Value::as_array)
                        }
                        Some(_) => page.as_array().or_else(|| page.get("data")?.as_array()),
                        None => page
                            .as_array()
                            .or_else(|| page.get("data")?.as_array())
                            .or_else(|| page.get("models")?.as_array()),
                    };
                    models
                        .ok_or_else(|| discovery_error(&self.id))?
                        .iter()
                        .collect()
                }
            };

            for item in items {
                let wire = ModelInfo::deserialize(item).map_err(|_| discovery_error(&self.id))?;
                let Ok(behavior_id) = ModelId::try_new(wire.id) else {
                    continue;
                };
                let Ok(model_id) =
                    ModelId::try_new(normalize_anthropic_model_id(behavior_id.as_ref()))
                else {
                    continue;
                };
                let mut capabilities = wire.capabilities.unwrap_or_default().into_capabilities();
                let mut metadata = Default::default();
                if self
                    .rules
                    .model_list_format
                    .map_or(self.profile == AnthropicProfile::GithubCopilot, |format| {
                        format == ModelListFormat::CopilotFiltered
                    })
                {
                    let copilot = CopilotModelExtension::deserialize(item)
                        .map_err(|_| discovery_error(&self.id))?;
                    if !copilot.visible() || !copilot.uses_messages_endpoint() {
                        continue;
                    }
                    metadata = copilot.metadata(behavior_id.as_ref());
                    let copilot_capabilities = copilot.capabilities();
                    // Copilot's defaults for absent fields are not explicit
                    // declarations about the model's Messages capability.
                    capabilities = capabilities.merged_with_fallbacks_from(&ModelCapabilities {
                        text_input: CapabilitySupport::Unknown,
                        temperature_supported: CapabilitySupport::Unknown,
                        ..copilot_capabilities
                    });
                }
                let max_input_tokens = token_limit(wire.max_input_tokens);
                metadata.limits = ModelTokenLimits {
                    context_window_tokens: max_input_tokens,
                    max_input_tokens,
                    max_output_tokens: token_limit(wire.max_tokens),
                }
                .merged_with_fallbacks_from(&metadata.limits);
                let inferred = self.inferred_capabilities(&behavior_id);
                reported.insert(model_id.clone(), capabilities.clone());
                models.push(Model {
                    provider_id: ProviderId::new(PROVIDER_ID),
                    adapter_id: None,
                    id: model_id,
                    catalog_model_id: None,
                    display_name: wire.display_name.or(wire.name),
                    native_compaction: true,
                    capabilities: capabilities.merged_with_fallbacks_from(&inferred),
                    metadata,
                    thinking_modes: self.model_thinking_modes(&behavior_id),
                    speed_modes: BTreeMap::new(),
                });
            }
            if next.is_none() {
                break;
            }
        }

        *self
            .discovered_capabilities
            .write()
            .unwrap_or_else(|error| error.into_inner()) = reported;
        Ok(models)
    }

    pub(super) fn effective_capabilities(&self, model: &ModelId) -> ModelCapabilities {
        let inferred = self.inferred_capabilities(model);
        let reported = self
            .discovered_capabilities
            .read()
            .unwrap_or_else(|error| error.into_inner());
        match reported.get(model) {
            Some(reported) => reported.clone().merged_with_fallbacks_from(&inferred),
            None => inferred,
        }
    }

    fn inferred_capabilities(&self, model: &ModelId) -> ModelCapabilities {
        let mut capabilities = default_capability_registry()
            .capabilities_for_family(self.capability_family, model.as_ref());
        if self.profile == AnthropicProfile::Standard && supports_native_schema(model.as_ref()) {
            capabilities.structured_output = CapabilitySupport::Supported;
        }
        if anthropic_model_rejects_sampling(model.as_ref()) {
            capabilities.temperature_supported = CapabilitySupport::Unsupported;
        }
        capabilities
    }

    pub(super) fn supports_schema_tool(&self, model: &ModelId) -> bool {
        let reported = self
            .discovered_capabilities
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .get(model)
            .map(|capabilities| capabilities.tool_calling);
        match reported {
            Some(CapabilitySupport::Supported) => true,
            Some(CapabilitySupport::Unsupported) => false,
            Some(CapabilitySupport::Unknown) | None => {
                // The protocol default alone does not confirm tool support for unknown models.
                model_slug(model.as_ref()).starts_with("claude-")
                    && self
                        .inferred_capabilities(model)
                        .tool_calling
                        .is_supported()
            }
        }
    }
}

fn token_limit(value: Option<u64>) -> Option<u32> {
    value
        .filter(|limit| *limit > 0)
        .map(|limit| u32::try_from(limit).unwrap_or(u32::MAX))
}

fn discovery_error(provider: &str) -> ProviderError {
    ProviderError::classified(
        provider,
        ProviderErrorKind::MalformedResponse,
        "invalid Anthropic model list response",
        false,
    )
}

fn model_slug(model: &str) -> String {
    model
        .rsplit('/')
        .next()
        .unwrap_or(model)
        .to_ascii_lowercase()
        .replace('.', "-")
}

fn starts_with_model(model: &str, prefix: &str) -> bool {
    model
        .strip_prefix(prefix)
        .is_some_and(|suffix| suffix.is_empty() || suffix.starts_with('-'))
}

fn supports_native_schema(model: &str) -> bool {
    let model = model_slug(model);
    [
        "claude-opus-5",
        "claude-sonnet-5",
        "claude-haiku-5-5",
        "claude-fable-5",
        "claude-mythos-5",
        "claude-mythos-preview",
        "claude-opus-4-8",
        "claude-opus-4-7",
        "claude-opus-4-6",
        "claude-opus-4-5",
        "claude-sonnet-4-6",
        "claude-haiku-4-5",
    ]
    .into_iter()
    .any(|prefix| starts_with_model(&model, prefix))
}
