//! Catalog projections and settings paths used by Provider Studio.

pub(crate) use agena_api::resource::model_catalog::*;

pub(crate) fn provider_model_settings_path(
    provider_id: &str,
    adapter_id: &str,
    model_id: &str,
) -> String {
    format!(
        "providers.{}.adapters.{}.models.{}",
        quoted_settings_segment(provider_id),
        quoted_settings_segment(adapter_id),
        quoted_settings_segment(model_id),
    )
}

/// Return the stable model id used by Agena for one adapter route.
///
/// Anthropic model discovery can return CPA's reversible `claude-fable-5-dd-`
/// aliases, so Provider Studio uses the same stable identity as runtime config.
pub(crate) fn canonical_provider_model_id(adapter_id: &str, model_id: &str) -> String {
    if adapter_id == "anthropic" {
        agena_provider::normalize_anthropic_model_id(model_id)
    } else {
        model_id.to_owned()
    }
}

pub(crate) fn provider_settings_path(provider_id: &str) -> String {
    format!("providers.{}", quoted_settings_segment(provider_id))
}

pub(crate) fn quoted_settings_segment(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}
