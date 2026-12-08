use serde::{Deserialize, Serialize};

use crate::{ModelId, ModelLifecycle};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
/// Token limit metadata for a model.
pub struct ModelTokenLimits {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_window_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_input_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_output_tokens: Option<u32>,
}
impl ModelTokenLimits {
    /// Return `true` when no token limit fields are populated.
    pub fn is_empty(&self) -> bool {
        self.context_window_tokens.is_none()
            && self.max_input_tokens.is_none()
            && self.max_output_tokens.is_none()
    }
    /// Fill unset token limit fields in `self` from `fallback`.
    pub fn merged_with_fallbacks_from(self, fallback: &Self) -> Self {
        Self {
            context_window_tokens: self
                .context_window_tokens
                .or(fallback.context_window_tokens),
            max_input_tokens: self.max_input_tokens.or(fallback.max_input_tokens),
            max_output_tokens: self.max_output_tokens.or(fallback.max_output_tokens),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
/// Pricing metadata for a model.
pub struct ModelPricing {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_usd_per_million_tokens: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_usd_per_million_tokens: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_usd_per_million_tokens: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_usd_per_million_tokens: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tiers: Vec<ModelPricingTier>,
}
impl ModelPricing {
    /// Return `true` when no per-million-token prices or tiers are populated.
    pub fn is_empty(&self) -> bool {
        self.input_usd_per_million_tokens.is_none()
            && self.output_usd_per_million_tokens.is_none()
            && self.cache_read_usd_per_million_tokens.is_none()
            && self.cache_write_usd_per_million_tokens.is_none()
            && self.tiers.is_empty()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
/// Pricing tier (context size) within model pricing.
pub struct ModelPricingTier {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier_type: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_tokens: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_usd_per_million_tokens: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_usd_per_million_tokens: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_read_usd_per_million_tokens: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_write_usd_per_million_tokens: Option<String>,
}
impl ModelPricingTier {
    /// Return `true` when all tier fields are unset.
    pub fn is_empty(&self) -> bool {
        self.tier_type.is_none()
            && self.size_tokens.is_none()
            && self.input_usd_per_million_tokens.is_none()
            && self.output_usd_per_million_tokens.is_none()
            && self.cache_read_usd_per_million_tokens.is_none()
            && self.cache_write_usd_per_million_tokens.is_none()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
/// Full metadata for a model: lifecycle, limits, pricing, description.
pub struct ModelMetadata {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<ModelLifecycle>,
    #[serde(default, skip_serializing_if = "ModelTokenLimits::is_empty")]
    pub limits: ModelTokenLimits,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge_cutoff: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub release_date: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_updated: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open_weights: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_parallel_tool_calls: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub supports_verbosity: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_verbosity: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verbosity_levels: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_default_verbosity: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_temperature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_top_p: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_top_k: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_reasoning_interleaved: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub assistant_reasoning_field: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub output_modalities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pricing: Option<ModelPricing>,
}
impl ModelMetadata {
    /// Return `true` when all metadata fields are unset or empty.
    pub fn is_empty(&self) -> bool {
        self.lifecycle.is_none()
            && self.limits.is_empty()
            && self.description.is_none()
            && self.knowledge_cutoff.is_none()
            && self.release_date.is_none()
            && self.last_updated.is_none()
            && self.open_weights.is_none()
            && self.supports_parallel_tool_calls.is_none()
            && self.supports_verbosity.is_none()
            && self.default_verbosity.is_none()
            && self.verbosity_levels.is_empty()
            && self.provider_default_verbosity.is_none()
            && self.default_temperature.is_none()
            && self.default_top_p.is_none()
            && self.default_top_k.is_none()
            && self.assistant_reasoning_interleaved.is_none()
            && self.assistant_reasoning_field.is_none()
            && self.output_modalities.is_empty()
            && self.pricing.is_none()
    }
    /// Return normalized supported verbosity levels for the model, including `default_verbosity` if present.
    pub fn supported_verbosity_levels_for_model(&self, _model_id: &ModelId) -> Vec<String> {
        if self.supports_verbosity == Some(false) {
            return Vec::new();
        }
        let default = self
            .default_verbosity
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .map(str::to_ascii_lowercase);
        let mut levels = normalize_model_verbosity_levels(self.verbosity_levels.clone());
        if let Some(default) = default
            && !levels.iter().any(|v| v == &default)
        {
            levels.push(default);
        }
        levels
    }
    /// Return `true` when `verbosity` (case-insensitive) is supported by this model.
    pub fn supports_verbosity_level_for_model(&self, model_id: &ModelId, verbosity: &str) -> bool {
        let normalized = verbosity.trim().to_ascii_lowercase();
        self.supported_verbosity_levels_for_model(model_id)
            .into_iter()
            .any(|v| v == normalized)
    }
    /// Return `true` when the model explicitly declares parallel tool-call support.
    pub fn supports_parallel_tool_calls_for_model(&self) -> bool {
        self.supports_parallel_tool_calls.unwrap_or(false)
    }
    /// Parse `default_temperature` as a finite non-negative `f32`, if valid.
    pub fn parsed_default_temperature(&self) -> Option<f32> {
        parse_optional_f32(self.default_temperature.as_deref(), |v| {
            v.is_finite() && v >= 0.0
        })
    }
    /// Parse `default_top_p` as a finite `f32` in `(0.0, 1.0]`, if valid.
    pub fn parsed_default_top_p(&self) -> Option<f32> {
        parse_optional_f32(self.default_top_p.as_deref(), |v| {
            v.is_finite() && v > 0.0 && v <= 1.0
        })
    }
    /// Fill unset or empty metadata fields in `self` from `f`.
    pub fn merged_with_fallbacks_from(self, f: &Self) -> Self {
        Self {
            lifecycle: self.lifecycle.or(f.lifecycle),
            limits: self.limits.merged_with_fallbacks_from(&f.limits),
            description: self.description.or_else(|| f.description.clone()),
            knowledge_cutoff: self.knowledge_cutoff.or_else(|| f.knowledge_cutoff.clone()),
            release_date: self.release_date.or_else(|| f.release_date.clone()),
            last_updated: self.last_updated.or_else(|| f.last_updated.clone()),
            open_weights: self.open_weights.or(f.open_weights),
            supports_parallel_tool_calls: self
                .supports_parallel_tool_calls
                .or(f.supports_parallel_tool_calls),
            supports_verbosity: self.supports_verbosity.or(f.supports_verbosity),
            default_verbosity: self
                .default_verbosity
                .or_else(|| f.default_verbosity.clone()),
            verbosity_levels: if self.verbosity_levels.is_empty() {
                f.verbosity_levels.clone()
            } else {
                self.verbosity_levels
            },
            provider_default_verbosity: self
                .provider_default_verbosity
                .or_else(|| f.provider_default_verbosity.clone()),
            default_temperature: self
                .default_temperature
                .or_else(|| f.default_temperature.clone()),
            default_top_p: self.default_top_p.or_else(|| f.default_top_p.clone()),
            default_top_k: self.default_top_k.or(f.default_top_k),
            assistant_reasoning_interleaved: self
                .assistant_reasoning_interleaved
                .or(f.assistant_reasoning_interleaved),
            assistant_reasoning_field: self
                .assistant_reasoning_field
                .or_else(|| f.assistant_reasoning_field.clone()),
            output_modalities: if self.output_modalities.is_empty() {
                f.output_modalities.clone()
            } else {
                self.output_modalities
            },
            pricing: self.pricing.or_else(|| f.pricing.clone()),
        }
    }
}
fn normalize_model_verbosity_levels(values: Vec<String>) -> Vec<String> {
    let mut normalized = Vec::new();
    for value in values {
        let value = value.trim().to_ascii_lowercase();
        if !value.is_empty() && !normalized.contains(&value) {
            normalized.push(value);
        }
    }
    normalized
}
fn parse_optional_f32(value: Option<&str>, predicate: impl Fn(f32) -> bool) -> Option<f32> {
    value
        .and_then(|v| v.trim().parse().ok())
        .filter(|v| predicate(*v))
}
/// Trim and validate an optional decimal temperature string (`>= 0.0`).
pub fn normalize_model_default_temperature(value: Option<String>) -> Option<String> {
    normalize_decimal(value, |v| v.is_finite() && v >= 0.0)
}
/// Trim and validate an optional decimal `top_p` string (`0.0 < v <= 1.0`).
pub fn normalize_model_default_top_p(value: Option<String>) -> Option<String> {
    normalize_decimal(value, |v| v.is_finite() && v > 0.0 && v <= 1.0)
}
/// Filter out zero values from an optional `top_k` setting.
pub fn normalize_model_default_top_k(value: Option<u32>) -> Option<u32> {
    value.filter(|v| *v > 0)
}
/// Normalize an assistant reasoning replay field name to `"reasoning_content"` or `"reasoning_details"`.
pub fn normalize_model_assistant_reasoning_field(value: Option<String>) -> Option<String> {
    value.and_then(|raw| {
        let v = raw.trim().to_ascii_lowercase();
        matches!(v.as_str(), "reasoning_content" | "reasoning_details").then_some(v)
    })
}
/// Trim and discard empty output modality strings.
pub fn normalize_model_output_modalities(values: impl IntoIterator<Item = String>) -> Vec<String> {
    values
        .into_iter()
        .filter_map(|v| {
            let v = v.trim();
            (!v.is_empty()).then(|| v.to_owned())
        })
        .collect()
}
/// Return `None` when `pricing` is empty, otherwise keep `Some(pricing)`.
pub fn non_empty_model_pricing(pricing: Option<ModelPricing>) -> Option<ModelPricing> {
    pricing.filter(|v| !v.is_empty())
}
fn normalize_decimal(value: Option<String>, predicate: impl Fn(f32) -> bool) -> Option<String> {
    value.and_then(|raw| {
        let trimmed = raw.trim();
        (!trimmed.is_empty()).then_some(trimmed).and_then(|v| {
            v.parse::<f32>()
                .ok()
                .filter(|n| predicate(*n))
                .map(|_| v.to_owned())
        })
    })
}
