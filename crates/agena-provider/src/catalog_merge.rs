use std::collections::BTreeMap;

use agena_domain::{ModelPricing, ModelSpeedModeRequestOverride};

use crate::{
    CapabilitySelectionPatch, CatalogDefinitionSourcePriority, CatalogModelDefinition,
    ConfiguredModeDefault, ConfiguredModelModeMap, ConfiguredModelSpeedMode,
    ConfiguredModelThinkingMode, ModelCapabilityPatch, ModelCatalogDocument,
};

pub(super) trait CatalogConfiguredMode {
    fn is_default(&self) -> Option<bool>;
    fn is_default_mut(&mut self) -> &mut Option<bool>;
    fn display_name(&self) -> &Option<String>;
    fn display_name_mut(&mut self) -> &mut Option<String>;
    fn description(&self) -> &Option<String>;
    fn description_mut(&mut self) -> &mut Option<String>;
    fn request_override(&self) -> &ModelSpeedModeRequestOverride;
    fn request_override_mut(&mut self) -> &mut ModelSpeedModeRequestOverride;
    fn adapter_overrides(&self) -> &BTreeMap<String, ModelSpeedModeRequestOverride>;
    fn adapter_overrides_mut(&mut self) -> &mut BTreeMap<String, ModelSpeedModeRequestOverride>;
    fn disabled(&self) -> bool;
    fn disabled_mut(&mut self) -> &mut bool;
}

macro_rules! impl_catalog_configured_mode {
    ($ty:path) => {
        impl CatalogConfiguredMode for $ty {
            fn is_default(&self) -> Option<bool> {
                self.is_default
            }
            fn is_default_mut(&mut self) -> &mut Option<bool> {
                &mut self.is_default
            }
            fn display_name(&self) -> &Option<String> {
                &self.display_name
            }
            fn display_name_mut(&mut self) -> &mut Option<String> {
                &mut self.display_name
            }
            fn description(&self) -> &Option<String> {
                &self.description
            }
            fn description_mut(&mut self) -> &mut Option<String> {
                &mut self.description
            }
            fn request_override(&self) -> &ModelSpeedModeRequestOverride {
                &self.request_override
            }
            fn request_override_mut(&mut self) -> &mut ModelSpeedModeRequestOverride {
                &mut self.request_override
            }
            fn adapter_overrides(&self) -> &BTreeMap<String, ModelSpeedModeRequestOverride> {
                &self.adapter_overrides
            }
            fn adapter_overrides_mut(
                &mut self,
            ) -> &mut BTreeMap<String, ModelSpeedModeRequestOverride> {
                &mut self.adapter_overrides
            }
            fn disabled(&self) -> bool {
                self.disabled
            }
            fn disabled_mut(&mut self) -> &mut bool {
                &mut self.disabled
            }
        }
    };
}
impl_catalog_configured_mode!(ConfiguredModelThinkingMode);
impl_catalog_configured_mode!(ConfiguredModelSpeedMode);

fn fill_missing_option<T: Clone>(current: &mut Option<T>, next: &Option<T>) {
    if current.is_none() {
        *current = next.clone();
    }
}

fn merge_mode_default(current: &mut ConfiguredModeDefault, next: &ConfiguredModeDefault) {
    if matches!(current, ConfiguredModeDefault::Inherit) {
        *current = next.clone();
    }
}

fn merge_catalog_mode_maps<Mode>(
    current: &mut BTreeMap<String, Mode>,
    next: &BTreeMap<String, Mode>,
    merge_mode: impl Fn(&mut Mode, &Mode),
) where
    Mode: Clone + CatalogConfiguredMode,
{
    let mut default_name = current
        .iter()
        .find(|(_, mode)| mode.is_default() == Some(true))
        .map(|(name, _)| name.clone());
    for (name, mode) in next {
        let mut mode = mode.clone();
        if mode.is_default() == Some(true) {
            if default_name.is_some() && default_name.as_ref() != Some(name) {
                *mode.is_default_mut() = None;
            } else {
                default_name = Some(name.clone());
            }
        }
        current
            .entry(name.clone())
            .and_modify(|existing| merge_mode(existing, &mode))
            .or_insert(mode);
    }
}

pub(super) fn merge_catalog_mode_groups<Mode: Clone + CatalogConfiguredMode>(
    current: &mut ConfiguredModelModeMap<Mode>,
    next: &ConfiguredModelModeMap<Mode>,
    merge_mode: impl Fn(&mut Mode, &Mode),
) {
    merge_catalog_mode_maps(&mut current.modes, &next.modes, merge_mode);
    merge_mode_default(&mut current.default, &next.default);
}

fn merge_mode_adapter_overrides_fill_missing(
    current: &mut BTreeMap<String, ModelSpeedModeRequestOverride>,
    next: &BTreeMap<String, ModelSpeedModeRequestOverride>,
) {
    for (adapter_id, override_patch) in next {
        merge_speed_mode_request_override_fill_missing(
            current.entry(adapter_id.clone()).or_default(),
            override_patch,
        );
    }
}

fn merge_mode_adapter_overrides_override(
    current: &mut BTreeMap<String, ModelSpeedModeRequestOverride>,
    next: &BTreeMap<String, ModelSpeedModeRequestOverride>,
) {
    for (adapter_id, override_patch) in next {
        let merged = current
            .get(adapter_id)
            .cloned()
            .unwrap_or_default()
            .merged_with(override_patch);
        current.insert(adapter_id.clone(), merged);
    }
}

fn merge_catalog_configured_mode_fill_missing<Mode: CatalogConfiguredMode>(
    current: &mut Mode,
    next: &Mode,
    merge_extra: impl Fn(&mut Mode, &Mode),
) {
    if current.is_default().is_none() {
        *current.is_default_mut() = next.is_default();
    }
    fill_missing_option(current.display_name_mut(), next.display_name());
    fill_missing_option(current.description_mut(), next.description());
    merge_extra(current, next);
    merge_speed_mode_request_override_fill_missing(
        current.request_override_mut(),
        next.request_override(),
    );
    merge_mode_adapter_overrides_fill_missing(
        current.adapter_overrides_mut(),
        next.adapter_overrides(),
    );
    *current.disabled_mut() |= next.disabled();
}

fn merge_catalog_configured_mode_override<Mode: CatalogConfiguredMode>(
    current: &mut Mode,
    next: &Mode,
    merge_extra: impl Fn(&mut Mode, &Mode),
) {
    if current.is_default().is_none() {
        *current.is_default_mut() = next.is_default();
    }
    fill_missing_option(current.display_name_mut(), next.display_name());
    fill_missing_option(current.description_mut(), next.description());
    merge_extra(current, next);
    let merged = current
        .request_override()
        .merged_with(next.request_override());
    *current.request_override_mut() = merged;
    merge_mode_adapter_overrides_override(
        current.adapter_overrides_mut(),
        next.adapter_overrides(),
    );
    *current.disabled_mut() |= next.disabled();
}

pub(super) fn merge_catalog_thinking_mode(
    current: &mut ConfiguredModelThinkingMode,
    next: &ConfiguredModelThinkingMode,
) {
    merge_catalog_configured_mode_fill_missing(current, next, |current, next| {
        fill_missing_option(&mut current.preset, &next.preset);
        fill_missing_option(&mut current.thinking, &next.thinking);
        fill_missing_option(&mut current.strategy, &next.strategy);
        fill_missing_option(&mut current.effort, &next.effort);
        fill_missing_option(&mut current.budget_tokens, &next.budget_tokens);
        fill_missing_option(&mut current.display, &next.display);
    });
}

pub(super) fn merge_catalog_speed_mode_fill_missing(
    current: &mut ConfiguredModelSpeedMode,
    next: &ConfiguredModelSpeedMode,
) {
    merge_catalog_configured_mode_fill_missing(current, next, |_, _| {});
}

fn merge_catalog_speed_mode(
    current: &mut ConfiguredModelSpeedMode,
    next: &ConfiguredModelSpeedMode,
) {
    merge_catalog_configured_mode_override(current, next, |_, _| {});
}

/// Fill missing fields from a live or lower-priority definition.
///
/// Descriptive fields and thinking-mode patches retain the primary value.
/// Speed-mode request patches deliberately apply the incoming override, unlike
/// the fill-missing policy used when merging public sources.
pub fn merge_catalog_definition(
    current: &mut CatalogModelDefinition,
    next: &CatalogModelDefinition,
) {
    if current.lifecycle.is_none() {
        current.lifecycle = next.lifecycle;
    }
    if current.context_window_tokens.is_none() {
        current.context_window_tokens = next.context_window_tokens;
    }
    if current.max_input_tokens.is_none() {
        current.max_input_tokens = next.max_input_tokens;
    }
    if current.max_output_tokens.is_none() {
        current.max_output_tokens = next.max_output_tokens;
    }
    fill_missing_option(&mut current.description, &next.description);
    fill_missing_option(&mut current.knowledge_cutoff, &next.knowledge_cutoff);
    fill_missing_option(&mut current.release_date, &next.release_date);
    fill_missing_option(&mut current.last_updated, &next.last_updated);
    if current.open_weights.is_none() {
        current.open_weights = next.open_weights;
    }
    if current.supports_parallel_tool_calls.is_none() {
        current.supports_parallel_tool_calls = next.supports_parallel_tool_calls;
    }
    merge_provider_sources(&mut current.provider_sources, &next.provider_sources);
    merge_verbosity_profiles_fill_missing(
        &mut current.verbosity_by_provider,
        &next.verbosity_by_provider,
    );
    if current.supports_verbosity.is_none() {
        current.supports_verbosity = next.supports_verbosity;
    }
    fill_missing_option(&mut current.default_verbosity, &next.default_verbosity);
    fill_missing_option(&mut current.default_temperature, &next.default_temperature);
    fill_missing_option(&mut current.default_top_p, &next.default_top_p);
    if current.default_top_k.is_none() {
        current.default_top_k = next.default_top_k;
    }
    if current.assistant_reasoning_interleaved.is_none() {
        current.assistant_reasoning_interleaved = next.assistant_reasoning_interleaved;
    }
    fill_missing_option(
        &mut current.assistant_reasoning_field,
        &next.assistant_reasoning_field,
    );
    merge_unique(&mut current.output_modalities, &next.output_modalities);
    merge_model_pricing(&mut current.pricing, next.pricing.as_ref());
    fill_missing_option(&mut current.display_name, &next.display_name);
    fill_missing_option(&mut current.origin, &next.origin);
    merge_catalog_mode_groups(
        &mut current.thinking_modes,
        &next.thinking_modes,
        merge_catalog_thinking_mode,
    );
    merge_catalog_mode_maps(
        &mut current.speed_modes.modes,
        &next.speed_modes.modes,
        merge_catalog_speed_mode,
    );
    merge_mode_default(&mut current.speed_modes.default, &next.speed_modes.default);
    merge_capability_patch(&mut current.capabilities, &next.capabilities);
    merge_source_priority(&mut current.source_priority, &next.source_priority);
}

pub(super) fn merge_provider_sources(current: &mut Vec<String>, next: &[String]) {
    let mut sources: std::collections::BTreeSet<String> = current.iter().cloned().collect();
    sources.extend(next.iter().cloned());
    *current = sources.into_iter().collect();
}

fn merge_verbosity_profiles_fill_missing(
    current: &mut BTreeMap<String, crate::CatalogProviderVerbosityProfile>,
    next: &BTreeMap<String, crate::CatalogProviderVerbosityProfile>,
) {
    for (provider, profile) in next {
        current
            .entry(provider.clone())
            .or_insert_with(|| profile.clone());
    }
}

/// Merges one live provider document into a mutable catalog. Public catalog
/// definitions remain authoritative; live models fill fields they omit and
/// contribute models the public catalog does not yet contain.
pub fn merge_live_provider_catalog_document(
    current: &mut BTreeMap<String, CatalogModelDefinition>,
    next: ModelCatalogDocument,
) {
    for (model_id, definition) in next.models {
        current
            .entry(model_id)
            .and_modify(|existing| merge_catalog_definition(existing, &definition))
            .or_insert(definition);
    }
}

pub(super) fn merge_source_priority(
    current: &mut CatalogDefinitionSourcePriority,
    next: &CatalogDefinitionSourcePriority,
) {
    current.sort_priority = current.sort_priority.max(next.sort_priority);
    current.descriptive_priority = current.descriptive_priority.max(next.descriptive_priority);
    current.limits_priority = current.limits_priority.max(next.limits_priority);
    current.capability_priority = current.capability_priority.max(next.capability_priority);
    current.semantics_priority = current.semantics_priority.max(next.semantics_priority);
    current.pricing_priority = current.pricing_priority.max(next.pricing_priority);
    current.mode_priority = current.mode_priority.max(next.mode_priority);
}

/// Fill a request override with fields absent from the primary value.
pub fn merge_speed_mode_request_override_fill_missing(
    current: &mut ModelSpeedModeRequestOverride,
    next: &ModelSpeedModeRequestOverride,
) {
    for (key, value) in &next.headers {
        current
            .headers
            .entry(key.clone())
            .or_insert_with(|| value.clone());
    }
    merge_json_patch_maps_fill_missing(&mut current.body_patch, &next.body_patch);
}

/// Merges missing entries from `next` into `current` across a map of JSON patch values.
pub fn merge_json_patch_maps_fill_missing(
    current: &mut BTreeMap<String, serde_json::Value>,
    next: &BTreeMap<String, serde_json::Value>,
) {
    for (key, value) in next {
        match current.get_mut(key) {
            Some(existing) => merge_json_value_fill_missing(existing, value),
            None => {
                current.insert(key.clone(), value.clone());
            }
        }
    }
}

/// Recursively fills missing JSON object fields in `current` from `next`.
pub fn merge_json_value_fill_missing(current: &mut serde_json::Value, next: &serde_json::Value) {
    if let (serde_json::Value::Object(current), serde_json::Value::Object(next)) = (current, next) {
        for (key, value) in next {
            match current.get_mut(key) {
                Some(existing) => merge_json_value_fill_missing(existing, value),
                None => {
                    current.insert(key.clone(), value.clone());
                }
            }
        }
    }
}

/// Merges input and feature capability patches from `next` into `current`.
pub fn merge_capability_patch(current: &mut ModelCapabilityPatch, next: &ModelCapabilityPatch) {
    merge_selection_patch(&mut current.input, next.input.as_ref());
    merge_selection_patch(&mut current.features, next.features.as_ref());
}

/// Merges an optional `CapabilitySelectionPatch` from `next` into `current`.
pub fn merge_selection_patch<T: Clone + PartialEq>(
    current: &mut Option<CapabilitySelectionPatch<T>>,
    next: Option<&CapabilitySelectionPatch<T>>,
) {
    let Some(next) = next else { return };
    let Some(current_patch) = current.as_ref() else {
        *current = Some(next.clone());
        return;
    };
    let mut supported = current_patch.supported().to_vec();
    let mut unsupported = current_patch.unsupported().to_vec();
    merge_unique_without_conflicts(&mut supported, &unsupported, next.supported());
    merge_unique_without_conflicts(&mut unsupported, &supported, next.unsupported());
    *current =
        CapabilitySelectionPatch::optional_from_supported_unsupported(supported, unsupported);
}

/// Appends elements from `next` into `current` that are not already present.
pub fn merge_unique<T: Clone + PartialEq>(current: &mut Vec<T>, next: &[T]) {
    for value in next {
        if !current.contains(value) {
            current.push(value.clone());
        }
    }
}

fn merge_unique_without_conflicts<T: Clone + PartialEq>(
    current: &mut Vec<T>,
    opposite: &[T],
    next: &[T],
) {
    for value in next {
        if !opposite.contains(value) && !current.contains(value) {
            current.push(value.clone());
        }
    }
}

/// Merges missing `ModelPricing` fields from `next` into `current`.
pub fn merge_model_pricing(current: &mut Option<ModelPricing>, next: Option<&ModelPricing>) {
    match (current.as_mut(), next) {
        (None, Some(next)) => *current = Some(next.clone()),
        (Some(current), Some(next)) => {
            if current.input_usd_per_million_tokens.is_none() {
                current.input_usd_per_million_tokens = next.input_usd_per_million_tokens.clone();
            }
            if current.output_usd_per_million_tokens.is_none() {
                current.output_usd_per_million_tokens = next.output_usd_per_million_tokens.clone();
            }
            if current.cache_read_usd_per_million_tokens.is_none() {
                current.cache_read_usd_per_million_tokens =
                    next.cache_read_usd_per_million_tokens.clone();
            }
            if current.cache_write_usd_per_million_tokens.is_none() {
                current.cache_write_usd_per_million_tokens =
                    next.cache_write_usd_per_million_tokens.clone();
            }
            for tier in &next.tiers {
                match current.tiers.iter_mut().find(|existing| {
                    existing.tier_type == tier.tier_type && existing.size_tokens == tier.size_tokens
                }) {
                    Some(existing) => {
                        if existing.input_usd_per_million_tokens.is_none() {
                            existing.input_usd_per_million_tokens =
                                tier.input_usd_per_million_tokens.clone();
                        }
                        if existing.output_usd_per_million_tokens.is_none() {
                            existing.output_usd_per_million_tokens =
                                tier.output_usd_per_million_tokens.clone();
                        }
                        if existing.cache_read_usd_per_million_tokens.is_none() {
                            existing.cache_read_usd_per_million_tokens =
                                tier.cache_read_usd_per_million_tokens.clone();
                        }
                        if existing.cache_write_usd_per_million_tokens.is_none() {
                            existing.cache_write_usd_per_million_tokens =
                                tier.cache_write_usd_per_million_tokens.clone();
                        }
                    }
                    None => current.tiers.push(tier.clone()),
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::merge_public_source_catalog_definition;
    use serde_json::json;

    fn definition(value: serde_json::Value) -> CatalogModelDefinition {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn public_modes_fill_missing_while_live_speed_patches_override() {
        let primary = definition(json!({
            "thinking_modes": {"default": null, "high": {
                "strategy": "effort", "effort": "high",
                "request_override": {"body_patch": {"nested": {"kept": 1}}}
            }},
            "speed_modes": {"default": "fast", "fast": {
                "display_name": "Primary", "request_override": {
                    "headers": {"x-policy": "primary"},
                    "body_patch": {"nested": {"kept": 1}}
                },
                "adapter_overrides": {"adapter": {
                    "headers": {"x-policy": "primary"}
                }}
            }}
        }));
        let next = definition(json!({
            "thinking_modes": {"default": "high", "high": {
                "strategy": "budget", "effort": "low", "budget_tokens": 4000,
                "request_override": {"body_patch": {"nested": {"kept": 2, "added": 3}}}
            }},
            "speed_modes": {"default": "slow", "fast": {
                "display_name": "Secondary", "description": "Missing description",
                "disabled": true, "request_override": {
                    "headers": {"x-policy": "secondary", "x-added": "yes"},
                    "body_patch": {"nested": {"kept": 2, "added": 3}}
                },
                "adapter_overrides": {"adapter": {
                    "headers": {"x-policy": "secondary", "x-added": "yes"}
                }}
            }}
        }));

        let mut public = primary.clone();
        merge_public_source_catalog_definition(&mut public, &next);
        let mut live = primary;
        merge_catalog_definition(&mut live, &next);
        assert_eq!(public.thinking_modes, live.thinking_modes);
        assert_eq!(public.thinking_modes.default, ConfiguredModeDefault::Clear);
        let thinking = &public.thinking_modes["high"];
        assert_eq!(
            thinking.strategy,
            Some(crate::ConfiguredThinkingStrategy::Effort)
        );
        assert_eq!(thinking.budget_tokens, Some(4000));
        assert_eq!(
            thinking.request_override.body_patch["nested"],
            json!({"kept": 1, "added": 3})
        );
        for merged in [&public, &live] {
            let speed = &merged.speed_modes["fast"];
            assert_eq!(merged.speed_modes.default.mode(), Some("fast"));
            assert_eq!(speed.display_name.as_deref(), Some("Primary"));
            assert_eq!(speed.description.as_deref(), Some("Missing description"));
            assert!(speed.disabled);
            assert_eq!(speed.request_override.headers["x-added"], "yes");
            assert_eq!(speed.adapter_overrides["adapter"].headers["x-added"], "yes");
        }
        assert_eq!(
            public.speed_modes["fast"].request_override.headers["x-policy"],
            "primary"
        );
        assert_eq!(
            live.speed_modes["fast"].request_override.headers["x-policy"],
            "secondary"
        );
        assert_eq!(
            public.speed_modes["fast"].adapter_overrides["adapter"].headers["x-policy"],
            "primary"
        );
        assert_eq!(
            live.speed_modes["fast"].adapter_overrides["adapter"].headers["x-policy"],
            "secondary"
        );
        assert_eq!(
            public.speed_modes["fast"].request_override.body_patch["nested"],
            json!({"kept": 1, "added": 3})
        );
        assert_eq!(
            live.speed_modes["fast"].request_override.body_patch["nested"],
            json!({"kept": 2, "added": 3})
        );
    }

    #[test]
    fn public_limit_priority_is_order_independent_and_missing_fields_are_filled() {
        let mut low = definition(json!({
            "provider_sources": ["low"], "context_window_tokens": 8000,
            "max_input_tokens": 7000
        }));
        low.source_priority.limits_priority = 1;
        low.source_priority.descriptive_priority = 4;
        let mut high = definition(json!({
            "provider_sources": ["high"], "context_window_tokens": 16000,
            "max_output_tokens": 4000
        }));
        high.source_priority.limits_priority = 2;
        high.source_priority.mode_priority = 3;
        let mut low_first = low.clone();
        merge_public_source_catalog_definition(&mut low_first, &high);
        let mut high_first = high;
        merge_public_source_catalog_definition(&mut high_first, &low);
        assert_eq!(low_first, high_first);
        assert_eq!(low_first.context_window_tokens, Some(16000));
        assert_eq!(low_first.max_input_tokens, Some(7000));
        assert_eq!(low_first.max_output_tokens, Some(4000));
        assert_eq!(low_first.provider_sources, ["high", "low"]);
        assert_eq!(low_first.source_priority.limits_priority, 2);
        assert_eq!(low_first.source_priority.descriptive_priority, 4);
        assert_eq!(low_first.source_priority.mode_priority, 3);

        let mut equal = low.clone();
        equal.context_window_tokens = Some(9000);
        merge_public_source_catalog_definition(&mut low, &equal);
        assert_eq!(low.context_window_tokens, Some(8000));
    }

    #[test]
    fn merging_modes_preserves_one_existing_default_and_fills_new_modes() {
        let mut current = CatalogModelDefinition::default();
        current.speed_modes.insert(
            "fast".into(),
            ConfiguredModelSpeedMode {
                is_default: Some(true),
                ..Default::default()
            },
        );
        let mut next = CatalogModelDefinition::default();
        next.speed_modes.insert(
            "slow".into(),
            ConfiguredModelSpeedMode {
                is_default: Some(true),
                ..Default::default()
            },
        );
        next.speed_modes.default = ConfiguredModeDefault::Mode("slow".into());
        merge_public_source_catalog_definition(&mut current, &next);
        assert_eq!(current.speed_modes["fast"].is_default, Some(true));
        assert_eq!(current.speed_modes["slow"].is_default, None);
        assert_eq!(current.speed_modes.default.mode(), Some("slow"));
    }
}
