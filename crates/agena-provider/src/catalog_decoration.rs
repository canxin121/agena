//! Pure model-catalog baseline decoration.
//!
//! These helpers combine stable catalog definitions with provider-visible
//! model values. They deliberately do not know how a concrete provider lists
//! models; runtime adapters supply those values at their composition boundary.

use std::collections::BTreeMap;

use agena_domain::{Model, ModelCapabilities, ModelMetadata, ModelSpeedMode, ModelThinkingMode};

use crate::{
    CatalogModelDefinition, ConfiguredModelDefinition, ConfiguredModelModeMap,
    ConfiguredModelSpeedMode, ConfiguredModelThinkingMode,
};

/// Converts a `CatalogModelDefinition` into a `ConfiguredModelDefinition`.
pub fn catalog_definition_to_provider_definition(
    definition: &CatalogModelDefinition,
) -> ConfiguredModelDefinition {
    definition.clone().into_configured_definition()
}

/// Applies a `CatalogModelDefinition` as baseline defaults over capability and metadata fallbacks.
pub fn apply_catalog_definition_as_baseline(
    definition: &CatalogModelDefinition,
    capability_fallback: &ModelCapabilities,
    metadata_fallback: &ModelMetadata,
    model: Model,
) -> Model {
    let configured = catalog_definition_to_provider_definition(definition);
    apply_configured_definition_as_baseline(
        &configured,
        capability_fallback,
        metadata_fallback,
        model,
    )
}

/// Apply a catalog definition as the authority for a route that follows the
/// catalog: every field the catalog defines wins over the route's own values and
/// the route only contributes what the catalog leaves undefined. Mode maps are
/// still unioned so a route may add selectors the catalog does not list.
///
/// This is the opposite precedence of [`apply_catalog_definition_as_baseline`]
/// and is what makes a catalog refresh take effect on the next model listing
/// without re-applying the catalog entry by hand.
pub fn apply_catalog_definition_as_authority(
    definition: &CatalogModelDefinition,
    capability_fallback: &ModelCapabilities,
    metadata_fallback: &ModelMetadata,
    model: Model,
) -> Model {
    let configured = catalog_definition_to_provider_definition(definition);
    apply_configured_definition_as_authority(
        &configured,
        capability_fallback,
        metadata_fallback,
        model,
    )
}

/// Applies a `ConfiguredModelDefinition` authoritatively over capability and metadata fallbacks.
pub fn apply_configured_definition_as_authority(
    configured: &ConfiguredModelDefinition,
    capability_fallback: &ModelCapabilities,
    metadata_fallback: &ModelMetadata,
    mut model: Model,
) -> Model {
    let catalog_capabilities = configured
        .capabilities
        .apply_to(ModelCapabilities::default());
    let route_capabilities = model
        .capabilities
        .clone()
        .merged_with_fallbacks_from(capability_fallback);
    model.capabilities = catalog_capabilities.merged_with_fallbacks_from(&route_capabilities);

    let catalog_metadata = configured.metadata();
    let route_metadata = model
        .metadata
        .clone()
        .merged_with_fallbacks_from(metadata_fallback);
    model.metadata = catalog_metadata.merged_with_fallbacks_from(&route_metadata);

    if let Some(display_name) = configured.display_name.clone() {
        model.display_name = Some(display_name);
    }
    model.thinking_modes =
        merge_catalog_baseline_thinking_modes(model.thinking_modes, &configured.thinking_modes);
    model.speed_modes =
        merge_catalog_baseline_speed_modes(model.speed_modes, &configured.speed_modes);
    model
}

/// Applies a `ConfiguredModelDefinition` as baseline defaults over capability and metadata fallbacks.
pub fn apply_configured_definition_as_baseline(
    configured: &ConfiguredModelDefinition,
    capability_fallback: &ModelCapabilities,
    metadata_fallback: &ModelMetadata,
    mut model: Model,
) -> Model {
    let catalog_capabilities = configured
        .capabilities
        .apply_to(ModelCapabilities::default());
    let primary_capabilities = if model.capabilities.is_default_placeholder() {
        capability_fallback.clone()
    } else {
        model
            .capabilities
            .clone()
            .merged_with_fallbacks_from(capability_fallback)
    };
    model.capabilities = primary_capabilities.merged_with_fallbacks_from(&catalog_capabilities);

    let catalog_metadata = configured.metadata();
    let primary_metadata = model
        .metadata
        .clone()
        .merged_with_fallbacks_from(metadata_fallback);
    model.metadata = primary_metadata.merged_with_fallbacks_from(&catalog_metadata);

    model.thinking_modes =
        merge_catalog_baseline_thinking_modes(model.thinking_modes, &configured.thinking_modes);
    model.speed_modes =
        merge_catalog_baseline_speed_modes(model.speed_modes, &configured.speed_modes);
    model
}

/// Apply a route's saved display name.
///
/// A display name has no capability or metadata slot, so the baseline merge
/// cannot carry it. A name the route saves overrides the catalog entry's, just
/// as every other field the route sets does; the catalog supplies one only when
/// the route has none.
pub fn apply_configured_display_name(
    configured: &ConfiguredModelDefinition,
    model: &mut Model,
    keep_existing: bool,
) {
    let Some(display_name) = configured.display_name.clone() else {
        return;
    };
    if keep_existing && model.display_name.is_some() {
        return;
    }
    model.display_name = Some(display_name);
}

trait CatalogBaselineMode {
    fn is_default(&self) -> bool;
    fn set_default(&mut self, is_default: bool);
    fn display_name(&self) -> &Option<String>;
    fn display_name_mut(&mut self) -> &mut Option<String>;
    fn description(&self) -> &Option<String>;
    fn description_mut(&mut self) -> &mut Option<String>;
    fn request_override(&self) -> &agena_domain::ModelSpeedModeRequestOverride;
    fn request_override_mut(&mut self) -> &mut agena_domain::ModelSpeedModeRequestOverride;
    fn adapter_overrides(&self) -> &BTreeMap<String, agena_domain::ModelSpeedModeRequestOverride>;
    fn adapter_overrides_mut(
        &mut self,
    ) -> &mut BTreeMap<String, agena_domain::ModelSpeedModeRequestOverride>;
}

macro_rules! impl_catalog_baseline_mode {
    ($ty:path) => {
        impl CatalogBaselineMode for $ty {
            fn is_default(&self) -> bool {
                self.is_default
            }

            fn set_default(&mut self, is_default: bool) {
                self.is_default = is_default;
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

            fn request_override(&self) -> &agena_domain::ModelSpeedModeRequestOverride {
                &self.request_override
            }

            fn request_override_mut(&mut self) -> &mut agena_domain::ModelSpeedModeRequestOverride {
                &mut self.request_override
            }

            fn adapter_overrides(
                &self,
            ) -> &BTreeMap<String, agena_domain::ModelSpeedModeRequestOverride> {
                &self.adapter_overrides
            }

            fn adapter_overrides_mut(
                &mut self,
            ) -> &mut BTreeMap<String, agena_domain::ModelSpeedModeRequestOverride> {
                &mut self.adapter_overrides
            }
        }
    };
}

impl_catalog_baseline_mode!(ModelThinkingMode);
impl_catalog_baseline_mode!(ModelSpeedMode);

fn fill_missing_option<T: Clone>(current: &mut Option<T>, next: &Option<T>) {
    if current.is_none() {
        *current = next.clone();
    }
}

fn merge_baseline_adapter_overrides(
    primary: &mut BTreeMap<String, agena_domain::ModelSpeedModeRequestOverride>,
    baseline: &BTreeMap<String, agena_domain::ModelSpeedModeRequestOverride>,
) {
    for (adapter_id, override_patch) in baseline {
        match primary.remove(adapter_id.as_str()) {
            Some(existing) => {
                primary.insert(adapter_id.clone(), override_patch.merged_with(&existing));
            }
            None => {
                primary.insert(adapter_id.clone(), override_patch.clone());
            }
        }
    }
}

fn merge_catalog_baseline_mode<Mode>(
    mut primary: Mode,
    baseline: &Mode,
    merge_extra: impl Fn(&mut Mode, &Mode),
) -> Mode
where
    Mode: CatalogBaselineMode,
{
    fill_missing_option(primary.display_name_mut(), baseline.display_name());
    fill_missing_option(primary.description_mut(), baseline.description());
    merge_extra(&mut primary, baseline);
    let merged = baseline
        .request_override()
        .merged_with(primary.request_override());
    *primary.request_override_mut() = merged;
    merge_baseline_adapter_overrides(
        primary.adapter_overrides_mut(),
        baseline.adapter_overrides(),
    );
    primary
}

fn retain_mode_map_default<Mode: CatalogBaselineMode>(
    modes: &mut BTreeMap<String, Mode>,
    preferred: Option<&str>,
) {
    let fallback = preferred.map(ToOwned::to_owned).or_else(|| {
        modes
            .iter()
            .find(|(_, mode)| mode.is_default())
            .map(|(name, _)| name.clone())
    });
    for (name, mode) in modes {
        mode.set_default(fallback.as_deref() == Some(name.as_str()));
    }
}

/// Merges baseline catalog thinking modes into `primary` without overriding existing entries.
pub fn merge_catalog_baseline_thinking_modes(
    primary: Vec<ModelThinkingMode>,
    baseline: &ConfiguredModelModeMap<ConfiguredModelThinkingMode>,
) -> Vec<ModelThinkingMode> {
    let primary_default = primary
        .iter()
        .find(|mode| mode.is_default)
        .and_then(|mode| mode.selector().map(|selector| selector.into_owned()));
    let mut modes = primary
        .into_iter()
        .filter_map(|mode| {
            let selector = mode.selector()?.into_owned();
            Some((selector, mode))
        })
        .collect::<BTreeMap<_, _>>();

    for (name, configured) in baseline.iter() {
        if configured.disabled {
            continue;
        }
        let baseline_mode = crate::configured_thinking_mode_to_model(name, configured);
        let mode = match modes.remove(name) {
            Some(primary_mode) => {
                merge_catalog_baseline_mode(primary_mode, &baseline_mode, |primary, baseline| {
                    fill_missing_option(&mut primary.preset, &baseline.preset);
                    fill_missing_option(&mut primary.thinking, &baseline.thinking);
                })
            }
            None => baseline_mode,
        };
        modes.insert(name.to_string(), mode);
    }

    let default = primary_default
        .as_deref()
        .or_else(|| baseline.default.mode());
    retain_mode_map_default(&mut modes, default);
    let mut modes = modes.into_values().collect::<Vec<_>>();
    modes.sort_by(agena_domain::compare_thinking_mode_strength);
    modes
}

/// Merges baseline catalog speed modes into `primary` without overriding existing entries.
pub fn merge_catalog_baseline_speed_modes(
    primary: BTreeMap<String, ModelSpeedMode>,
    baseline: &ConfiguredModelModeMap<ConfiguredModelSpeedMode>,
) -> BTreeMap<String, ModelSpeedMode> {
    let primary_default = primary
        .iter()
        .find(|(_, mode)| mode.is_default)
        .map(|(name, _)| name.clone());
    let mut modes = primary;
    for (name, configured) in baseline.iter() {
        if configured.disabled {
            continue;
        }
        let Some(baseline_mode) = configured.apply_to_mode(None) else {
            continue;
        };
        let mode = match modes.remove(name) {
            Some(primary_mode) => {
                merge_catalog_baseline_mode(primary_mode, &baseline_mode, |_, _| {})
            }
            None => baseline_mode,
        };
        modes.insert(name.clone(), mode);
    }

    let default = primary_default
        .as_deref()
        .or_else(|| baseline.default.mode());
    retain_mode_map_default(&mut modes, default);
    modes
}

#[cfg(test)]
mod tests {
    use super::*;
    use agena_domain::Model;

    fn configured(display_name: Option<&str>) -> ConfiguredModelDefinition {
        ConfiguredModelDefinition {
            display_name: display_name.map(ToOwned::to_owned),
            ..Default::default()
        }
    }

    #[test]
    fn a_saved_route_display_name_reaches_the_model_listing() {
        let mut model = Model::new("fixture", "same-id");
        apply_configured_display_name(&configured(Some("Saved name")), &mut model, false);
        assert_eq!(model.display_name.as_deref(), Some("Saved name"));
    }

    #[test]
    fn baseline_decoration_does_not_invent_a_display_name() {
        // Baseline decoration fills capabilities and metadata only. A display
        // name is a route identity, so it is assigned explicitly rather than
        // copied through the baseline merge.
        let definition = CatalogModelDefinition {
            display_name: Some("Catalog name".to_owned()),
            ..Default::default()
        };
        let model = apply_catalog_definition_as_baseline(
            &definition,
            &ModelCapabilities::default(),
            &ModelMetadata::default(),
            Model::new("fixture", "same-id"),
        );
        assert_eq!(model.display_name, None);
    }
}
