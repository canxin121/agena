use super::{
    BTreeSet, CapabilitySupport, ChatCompletionResponse, CopilotModelExtension, Deserialize,
    ModelCapabilities, ModelInputModality, ModelMetadata, ModelThinkingMode, ModelTokenLimits,
    ProviderError, clamp_u64_to_u32, malformed_response, model_supports_input_modality, utils,
};
use agena_domain::{ReasoningEffort, ThinkingRequest};
use agena_provider::ModelListFormat;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum DashscopeReasoningProfile {
    Toggleable,
    AlwaysOn,
}

#[derive(Debug, Deserialize)]
struct ClineRecommendedModels {
    #[serde(default)]
    recommended: Vec<OpenAiRecommendedModel>,
    #[serde(default)]
    free: Vec<OpenAiRecommendedModel>,
    #[serde(rename = "clinePass", default)]
    cline_pass: Vec<OpenAiRecommendedModel>,
}

pub(super) fn parse_model_page(
    provider_id: &str,
    models_url: Option<&str>,
    format: Option<ModelListFormat>,
    mut page: serde_json::Value,
) -> Result<Vec<OpenAiListedModel>, ProviderError> {
    use serde_json::from_value;

    let cline = ["recommended", "free", "clinePass"];
    let expected = match format {
        Some(ModelListFormat::Standard | ModelListFormat::CopilotFiltered) => {
            page.is_array() || page.get("data").is_some()
        }
        Some(ModelListFormat::CodexModels) => page.get("models").is_some(),
        Some(ModelListFormat::ClineRecommended) => cline.iter().any(|key| page.get(key).is_some()),
        None => true,
    };
    if !expected {
        return Err(malformed_response(
            provider_id,
            "unexpected OpenAI model list format",
        ));
    }

    let models = if let Some(fields) = page.as_object_mut() {
        if let Some(data) = fields.remove("data").filter(|_| {
            !matches!(
                format,
                Some(ModelListFormat::CodexModels | ModelListFormat::ClineRecommended)
            )
        }) {
            from_value::<Vec<OpenAiCompatibleModel>>(data).map(|models| {
                models
                    .into_iter()
                    .map(OpenAiListedModel::Compatible)
                    .collect()
            })
        } else if let Some(models) = fields
            .remove("models")
            .filter(|_| format != Some(ModelListFormat::ClineRecommended))
        {
            from_value::<Vec<OpenAiCodexModel>>(models)
                .map(|models| models.into_iter().map(OpenAiListedModel::Codex).collect())
        } else if cline.iter().any(|key| fields.contains_key(*key)) {
            from_value::<ClineRecommendedModels>(page).map(|models| {
                cline_recommended_models_for_provider(
                    provider_id,
                    models_url,
                    models.recommended,
                    models.free,
                    models.cline_pass,
                )
                .into_iter()
                .map(OpenAiListedModel::Recommended)
                .collect()
            })
        } else {
            return Err(malformed_response(
                provider_id,
                "unrecognized OpenAI model list envelope",
            ));
        }
    } else {
        from_value::<Vec<OpenAiCompatibleModel>>(page).map(|models| {
            models
                .into_iter()
                .map(OpenAiListedModel::Compatible)
                .collect()
        })
    };
    models.map_err(|_| malformed_response(provider_id, "invalid OpenAI model list payload"))
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
pub(super) enum OpenAiChatCompletionResponse {
    Wrapped {
        data: ChatCompletionResponse,
        #[serde(default, rename = "success")]
        _success: Option<bool>,
    },
    Bare(ChatCompletionResponse),
}

#[derive(Debug)]
pub(super) enum OpenAiListedModel {
    Compatible(OpenAiCompatibleModel),
    Recommended(OpenAiRecommendedModel),
    Codex(OpenAiCodexModel),
}

#[derive(Debug, Deserialize)]
pub(super) struct OpenAiCompatibleModel {
    pub(super) id: String,
    #[serde(default, flatten)]
    pub(super) copilot: CopilotModelExtension,
    #[serde(default)]
    pub(super) display_name: Option<String>,
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(default, alias = "context_length")]
    pub(super) context_window_tokens: Option<u64>,
    #[serde(default, alias = "input_token_limit")]
    pub(super) max_input_tokens: Option<u64>,
    #[serde(default, alias = "max_completion_tokens")]
    pub(super) max_output_tokens: Option<u64>,
}

impl OpenAiCompatibleModel {
    pub(super) fn metadata(&self) -> ModelMetadata {
        let metadata = ModelMetadata {
            lifecycle: None,
            limits: ModelTokenLimits {
                context_window_tokens: self
                    .context_window_tokens
                    .or(self.max_input_tokens)
                    .map(clamp_u64_to_u32),
                max_input_tokens: self.max_input_tokens.map(clamp_u64_to_u32),
                max_output_tokens: self.max_output_tokens.map(clamp_u64_to_u32),
            },
            description: None,
            knowledge_cutoff: None,
            release_date: None,
            last_updated: None,
            open_weights: None,
            supports_parallel_tool_calls: None,
            supports_verbosity: None,
            default_verbosity: None,
            verbosity_levels: Vec::new(),
            provider_default_verbosity: None,
            default_temperature: None,
            default_top_p: None,
            default_top_k: None,
            assistant_reasoning_interleaved: None,
            assistant_reasoning_field: None,
            output_modalities: Vec::new(),
            pricing: None,
        };
        metadata.merged_with_fallbacks_from(&self.copilot.metadata(self.id.as_str()))
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct OpenAiRecommendedModel {
    pub(super) id: String,
    #[serde(default)]
    pub(super) display_name: Option<String>,
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(default)]
    pub(super) description: Option<String>,
}

impl OpenAiRecommendedModel {
    pub(super) fn metadata(&self) -> ModelMetadata {
        ModelMetadata {
            lifecycle: None,
            limits: ModelTokenLimits::default(),
            description: self
                .description
                .clone()
                .and_then(|value| utils::normalize_optional_text(Some(value))),
            knowledge_cutoff: None,
            release_date: None,
            last_updated: None,
            open_weights: None,
            supports_parallel_tool_calls: None,
            supports_verbosity: None,
            default_verbosity: None,
            verbosity_levels: Vec::new(),
            provider_default_verbosity: None,
            default_temperature: None,
            default_top_p: None,
            default_top_k: None,
            assistant_reasoning_interleaved: None,
            assistant_reasoning_field: None,
            output_modalities: Vec::new(),
            pricing: None,
        }
    }
}

pub(super) fn cline_recommended_models_for_provider(
    provider_id: &str,
    models_url: Option<&str>,
    recommended: Vec<OpenAiRecommendedModel>,
    free: Vec<OpenAiRecommendedModel>,
    cline_pass: Vec<OpenAiRecommendedModel>,
) -> Vec<OpenAiRecommendedModel> {
    let provider_key = provider_id.trim().to_ascii_lowercase();
    let models_url_key = models_url.unwrap_or_default().trim().to_ascii_lowercase();
    let is_cline_pass_provider = provider_key.contains("cline-pass")
        || provider_key.contains("cline_pass")
        || provider_key.contains("cline_api")
        || provider_key.contains("clineapi")
        || models_url_key.contains("/ai/cline/recommended-models");
    let mut selected = if is_cline_pass_provider {
        cline_pass
    } else {
        let mut combined = recommended;
        combined.extend(free);
        if combined.is_empty() {
            cline_pass
        } else {
            combined
        }
    };

    let mut seen = BTreeSet::new();
    selected.retain(|model| {
        let Some(id) = utils::normalize_optional_text(Some(model.id.clone())) else {
            return false;
        };
        seen.insert(id)
    });
    selected
}

/// Provider-specific catalog fields that have no equivalent on the shared model contract.
#[derive(Debug, Clone, Deserialize, serde::Serialize, PartialEq, Eq, Default)]
pub struct OpenAiCodexCatalogMetadata {
    pub visibility: Option<String>,
    pub effective_context_window_percent: Option<u64>,
}

#[derive(Debug, Deserialize)]
pub(super) struct OpenAiCodexModel {
    #[serde(default)]
    pub(super) slug: String,
    #[serde(default)]
    pub(super) display_name: Option<String>,
    #[serde(default)]
    pub(super) name: Option<String>,
    #[serde(default)]
    pub(super) description: Option<String>,
    #[serde(default)]
    pub(super) default_reasoning_level: Option<String>,
    #[serde(default)]
    pub(super) supported_reasoning_levels: Vec<OpenAiCodexReasoningLevel>,
    #[serde(default)]
    pub(super) support_verbosity: Option<bool>,
    #[serde(default)]
    pub(super) default_verbosity: Option<String>,
    #[serde(default)]
    pub(super) supports_parallel_tool_calls: Option<bool>,
    #[serde(default)]
    pub(super) context_window: Option<u64>,
    #[serde(default)]
    pub(super) max_context_window: Option<u64>,
    #[serde(default)]
    pub(super) input_modalities: Vec<String>,
    #[serde(flatten)]
    pub(super) catalog: OpenAiCodexCatalogMetadata,
}

impl OpenAiCodexModel {
    pub(super) fn thinking_modes(&self) -> Vec<ModelThinkingMode> {
        let default_selector = self
            .default_reasoning_level
            .as_deref()
            .and_then(codex_reasoning_selector);
        let mut modes = Vec::new();
        for level in &self.supported_reasoning_levels {
            let Some(selector) = codex_reasoning_selector(level.effort.as_str()) else {
                continue;
            };
            let thinking = if selector == "off" {
                ThinkingRequest::Disabled
            } else {
                let Some(effort) = reasoning_effort_from_selector(selector) else {
                    continue;
                };
                ThinkingRequest::Effort { effort }
            };
            if modes
                .iter()
                .any(|mode: &ModelThinkingMode| mode.selector().as_deref() == Some(selector))
            {
                continue;
            }
            modes.push(ModelThinkingMode {
                is_default: default_selector == Some(selector),
                display_name: None,
                description: level
                    .description
                    .as_ref()
                    .and_then(|value| utils::normalize_optional_text(Some(value.clone()))),
                preset: None,
                thinking: Some(thinking),
                request_override: Default::default(),
                adapter_overrides: Default::default(),
            });
        }
        if let Some(default_selector) = default_selector
            && !modes
                .iter()
                .any(|mode| mode.selector().as_deref() == Some(default_selector))
            && let Some(mode) = codex_thinking_mode(default_selector, None, true)
        {
            modes.push(mode);
        }
        modes
    }

    pub(super) fn metadata(&self) -> ModelMetadata {
        let description = self
            .description
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned);
        let provider_default_verbosity = self
            .default_verbosity
            .as_ref()
            .and_then(|value| utils::normalize_optional_text(Some(value.clone())));
        ModelMetadata {
            lifecycle: None,
            limits: ModelTokenLimits {
                context_window_tokens: self
                    .context_window
                    .or(self.max_context_window)
                    .map(clamp_u64_to_u32),
                max_input_tokens: self
                    .catalog
                    .effective_context_window_percent
                    .filter(|percent| (1..=100).contains(percent))
                    .zip(self.context_window.or(self.max_context_window))
                    .map(|(percent, window)| {
                        clamp_u64_to_u32((u128::from(window) * u128::from(percent) / 100) as u64)
                    }),
                max_output_tokens: None,
            },
            description,
            knowledge_cutoff: None,
            release_date: None,
            last_updated: None,
            open_weights: None,
            supports_parallel_tool_calls: self.supports_parallel_tool_calls,
            supports_verbosity: self.support_verbosity,
            default_verbosity: None,
            verbosity_levels: Vec::new(),
            provider_default_verbosity,
            default_temperature: None,
            default_top_p: None,
            default_top_k: None,
            assistant_reasoning_interleaved: None,
            assistant_reasoning_field: None,
            output_modalities: Vec::new(),
            pricing: None,
        }
    }

    pub(super) fn capabilities(&self) -> ModelCapabilities {
        let supports = |modality: ModelInputModality| {
            if self.input_modalities.is_empty() {
                return CapabilitySupport::Unknown;
            }
            if self
                .input_modalities
                .iter()
                .any(|value| model_supports_input_modality(value.as_str(), modality))
            {
                CapabilitySupport::Supported
            } else {
                CapabilitySupport::Unsupported
            }
        };
        let text_input = match supports(ModelInputModality::Text) {
            CapabilitySupport::Unsupported => CapabilitySupport::Unsupported,
            _ => CapabilitySupport::Supported,
        };
        ModelCapabilities {
            text_input,
            image_input: supports(ModelInputModality::Image),
            document_input: supports(ModelInputModality::Document),
            audio_input: supports(ModelInputModality::Audio),
            video_input: supports(ModelInputModality::Video),
            file_input: supports(ModelInputModality::File),
            tool_calling: if self.supports_parallel_tool_calls == Some(true) {
                CapabilitySupport::Supported
            } else {
                CapabilitySupport::Unknown
            },
            reasoning: if self.supported_reasoning_levels.is_empty() {
                CapabilitySupport::Unknown
            } else {
                CapabilitySupport::Supported
            },
            ..ModelCapabilities::default()
        }
    }
}

fn codex_thinking_mode(
    selector: &str,
    description: Option<String>,
    is_default: bool,
) -> Option<ModelThinkingMode> {
    let thinking = if selector == "off" {
        ThinkingRequest::Disabled
    } else {
        ThinkingRequest::Effort {
            effort: reasoning_effort_from_selector(selector)?,
        }
    };
    Some(ModelThinkingMode {
        is_default,
        display_name: None,
        description,
        preset: None,
        thinking: Some(thinking),
        request_override: Default::default(),
        adapter_overrides: Default::default(),
    })
}

fn codex_reasoning_selector(value: &str) -> Option<&'static str> {
    match value.trim().to_ascii_lowercase().as_str() {
        "none" | "off" | "disabled" => Some("off"),
        "minimal" => Some("minimal"),
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "xhigh" => Some("xhigh"),
        "max" => Some("max"),
        _ => None,
    }
}

fn reasoning_effort_from_selector(selector: &str) -> Option<ReasoningEffort> {
    match selector {
        "minimal" => Some(ReasoningEffort::Minimal),
        "low" => Some(ReasoningEffort::Low),
        "medium" => Some(ReasoningEffort::Medium),
        "high" => Some(ReasoningEffort::High),
        "xhigh" => Some(ReasoningEffort::Xhigh),
        "max" => Some(ReasoningEffort::Max),
        _ => None,
    }
}

#[derive(Debug, Deserialize)]
pub(super) struct OpenAiCodexReasoningLevel {
    effort: String,
    #[serde(default)]
    description: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn malformed_data_takes_precedence_over_cline_keys() {
        let page = json!({"data": {"id":"wrong-shape"}, "free": [{"id": "free-model"}]});
        assert!(parse_model_page("fixture", None, None, page).is_err());

        let page = json!({"free":[{"id":"free-model"}]});
        assert!(matches!(
            parse_model_page("fixture", None, None, page).unwrap().as_slice(),
            [OpenAiListedModel::Recommended(model)] if model.id == "free-model",
        ));
    }

    #[test]
    fn codex_catalog_keeps_visibility_and_effective_context_budget() {
        let page = json!({"models":[{
            "slug":"gpt-fixture", "visibility":"hide", "context_window": 1000,
            "effective_context_window_percent": 95,
        }]});
        let models = parse_model_page("fixture", None, None, page).unwrap();
        let [OpenAiListedModel::Codex(codex)] = models.as_slice() else {
            panic!("expected the Codex catalog");
        };
        assert_eq!(codex.catalog.visibility.as_deref(), Some("hide"));
        assert_eq!(codex.catalog.effective_context_window_percent, Some(95));
        assert_eq!(codex.metadata().limits.max_input_tokens, Some(950));
    }
}
