pub(crate) fn settings_edit_title(i18n: &I18n, field: &str) -> String {
    i18n.text_args(
        "overlay-settings-edit-title",
        &agena_tui::fl_args!("field" => field),
    )
}

pub(crate) fn editor_save_footer(i18n: &I18n, multiline: bool) -> String {
    ui_text::t(
        i18n,
        if multiline {
            "overlay-editor-footer-multiline"
        } else {
            "overlay-editor-footer-single-line"
        },
    )
}

pub(crate) fn settings_clear_label(i18n: &I18n) -> String {
    ui_text::t(i18n, "overlay-choice-clear-value")
}

pub(crate) fn settings_path_updated_message(i18n: &I18n, path: &str) -> String {
    i18n.text_args(
        "flash-settings-updated",
        &agena_tui::fl_args!("path" => path),
    )
}

pub(crate) fn settings_path_cleared_message(i18n: &I18n, path: &str) -> String {
    i18n.text_args(
        "flash-settings-cleared",
        &agena_tui::fl_args!("path" => path),
    )
}

pub(crate) fn provider_studio_availability(
    i18n: &I18n,
    availability: &ProviderAvailabilityStatus,
) -> Option<String> {
    match availability {
        ProviderAvailabilityStatus::Unavailable { reason } => Some(i18n.text_args(
            "overlay-provider-studio-unavailable",
            &agena_tui::fl_args!("reason" => reason.as_str()),
        )),
        ProviderAvailabilityStatus::Available => None,
    }
}

pub(crate) fn provider_studio_save_result_message(
    i18n: &I18n,
    result: &ProviderStudioSaveResult,
) -> String {
    let (key, args) = match result {
        ProviderStudioSaveResult::ProviderDraftSaved { provider_id, .. } => (
            "flash-provider-save-draft",
            agena_tui::fl_args!("provider" => provider_id.as_str()),
        ),
        ProviderStudioSaveResult::AdapterSaved {
            provider_id,
            adapter_id,
        } => (
            "flash-provider-save-adapter",
            agena_tui::fl_args!("provider" => provider_id.as_str(), "adapter" => adapter_id.as_str()),
        ),
        ProviderStudioSaveResult::ModelSaved {
            provider_id,
            adapter_id,
            model_id,
        } => (
            "flash-provider-save-configured-model",
            agena_tui::fl_args!("provider" => provider_id.as_str(), "adapter" => adapter_id.as_str(), "model" => model_id.as_str()),
        ),
        ProviderStudioSaveResult::ProviderDeleted { provider_id } => (
            "flash-provider-delete-provider",
            agena_tui::fl_args!("provider" => provider_id.as_str()),
        ),
        ProviderStudioSaveResult::AdapterDeleted {
            provider_id,
            adapter_id,
        } => (
            "flash-provider-delete-adapter-short",
            agena_tui::fl_args!("provider" => provider_id.as_str(), "adapter" => adapter_id.as_str()),
        ),
        ProviderStudioSaveResult::ModelDeleted {
            provider_id,
            adapter_id,
            model_id,
        } => (
            "flash-provider-delete-model",
            agena_tui::fl_args!("provider" => provider_id.as_str(), "adapter" => adapter_id.as_str(), "model" => model_id.as_str()),
        ),
    };
    i18n.text_args(key, &args)
}

pub(crate) fn provider_studio_save_error_message(
    i18n: &I18n,
    error: &ProviderStudioSaveFailure,
) -> String {
    match error {
        ProviderStudioSaveFailure::Validation(problem) => {
            provider_studio_save_validation_message(i18n, problem)
        }
        ProviderStudioSaveFailure::Other(problem) => problem.user.fallback.clone(),
    }
}

pub(crate) fn provider_studio_save_validation_message(
    i18n: &I18n,
    problem: &ProviderStudioValidationProblem,
) -> String {
    use ProviderStudioValidationField::*;
    let message = agena_failure::UserPresentation::validated(
        "tui.provider_studio_validation",
        &problem.message,
    )
    .fallback;
    let label = match problem.field {
        ProviderId => "provider-field-provider-id",
        EndpointBaseUrl => "provider-field-base-url",
        AuthMethod => "provider-field-auth-method",
        AuthConfig => "provider-field-auth-config",
        Credential => "provider-field-credentials",
        Adapter => "provider-field-adapter-id",
        UserAgent => "provider-field-user-agent",
        Model => "provider-field-model-id",
        Dialect => "provider-field-dialect",
        General => return message,
    };
    i18n.text_args(
        "flash-provider-studio-field-error",
        &agena_tui::fl_args!(
            "field" => problem.path.clone().unwrap_or_else(|| i18n.text(label)),
            "error" => message,
        ),
    )
}

pub(crate) fn provider_studio_model_count_label(i18n: &I18n, count: usize) -> String {
    i18n.text_args(
        "overlay-provider-studio-model-count",
        &agena_tui::fl_args!("count" => count as i64),
    )
}

/// Detail line for a Provider Studio model list item, rendered from the
/// catalog-enriched `ProviderModelResource` (the listing is enriched against
/// the model catalog at the application chokepoint). Shows the catalog
/// display name, lifecycle, context window, max output tokens, and pricing
/// when the catalog advertises them.
pub(crate) fn provider_studio_model_list_detail(
    i18n: &I18n,
    model: &ProviderModelResource,
) -> String {
    let mut parts = Vec::new();
    if let Some(display_name) = model
        .display_name
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        parts.push(display_name.to_owned());
    }
    // Active is the default state; only surface non-default lifecycle stages.
    if let Some(lifecycle) = model
        .metadata
        .lifecycle
        .filter(|lifecycle| !matches!(lifecycle, agena_api::resource::ModelLifecycle::Active))
    {
        parts.push(provider_studio_model_lifecycle_label(i18n, lifecycle));
    }
    if let Some(context_window) = model.metadata.context_window_tokens.map(|value| {
        i18n.text_args(
            "session-model-context-window",
            &agena_tui::fl_args!(
                "value" => crate::app_choice_helpers::format_compact_token_count(value as u64)
            ),
        )
    }) {
        parts.push(context_window);
    }
    if let Some(max_output) = model.metadata.max_output_tokens.map(|value| {
        i18n.text_args(
            "session-model-max-output",
            &agena_tui::fl_args!(
                "value" => crate::app_choice_helpers::format_compact_token_count(value as u64)
            ),
        )
    }) {
        parts.push(max_output);
    }
    let pricing = provider_studio_model_pricing_summary(i18n, model.metadata.pricing.as_ref());
    if !pricing.is_empty() {
        parts.push(pricing);
    }
    join_inline_segments(parts)
}

/// Localized lifecycle label for a model resource.
fn provider_studio_model_lifecycle_label(
    i18n: &I18n,
    lifecycle: agena_api::resource::ModelLifecycle,
) -> String {
    let key = match lifecycle {
        agena_api::resource::ModelLifecycle::Active => "overlay-model-catalog-lifecycle-active",
        agena_api::resource::ModelLifecycle::Preview => "overlay-model-catalog-lifecycle-preview",
        agena_api::resource::ModelLifecycle::Beta => "overlay-model-catalog-lifecycle-beta",
        agena_api::resource::ModelLifecycle::Alpha => "overlay-model-catalog-lifecycle-alpha",
        agena_api::resource::ModelLifecycle::Experimental => {
            "overlay-model-catalog-lifecycle-experimental"
        }
        agena_api::resource::ModelLifecycle::Deprecated => {
            "overlay-model-catalog-lifecycle-deprecated"
        }
    };
    ui_text::t(i18n, key)
}

/// Compact input/output pricing summary for a model resource, e.g.
/// `in $1.25/M · out $10/M`. Empty when no prices are advertised.
fn provider_studio_model_pricing_summary(
    i18n: &I18n,
    pricing: Option<&agena_api::resource::ModelPricing>,
) -> String {
    let Some(pricing) = pricing.filter(|pricing| !pricing.is_empty()) else {
        return String::new();
    };
    let mut parts = Vec::new();
    if let Some(value) = pricing.input_usd_per_million_tokens.as_deref() {
        parts.push(i18n.text_args(
            "overlay-model-catalog-price-input",
            &agena_tui::fl_args!("value" => value),
        ));
    }
    if let Some(value) = pricing.output_usd_per_million_tokens.as_deref() {
        parts.push(i18n.text_args(
            "overlay-model-catalog-price-output",
            &agena_tui::fl_args!("value" => value),
        ));
    }
    join_inline_segments(parts)
}

pub(crate) fn provider_studio_adapter_list_detail(
    i18n: &I18n,
    dialog: &ProviderStudioOverlay,
    adapter_id: &str,
) -> String {
    if let Some(adapter) = dialog
        .adapter_models
        .iter()
        .find(|adapter_models| adapter_models.adapter_id == adapter_id)
    {
        if adapter.failure.is_none() {
            return join_inline_segments(vec![
                provider_studio_model_count_label(i18n, adapter.models.len()),
                adapter
                    .resolved_base_url
                    .clone()
                    .unwrap_or_else(|| ui_text::t(i18n, "overlay-provider-studio-loaded")),
            ]);
        }
        return adapter.failure.as_ref().map_or_else(
            || ui_text::t(i18n, "overlay-provider-studio-error"),
            |problem| problem.user.fallback.clone(),
        );
    }
    if !provider_studio_adapter_selectable(dialog, adapter_id) {
        ui_text::t(i18n, "overlay-provider-studio-not-supported")
    } else if dialog.configured_adapter_ids.contains(adapter_id) {
        ui_text::t(i18n, "overlay-provider-studio-configured")
    } else {
        ui_text::t(i18n, "overlay-provider-studio-not-listed")
    }
}

// The shared editor expands tabs to spaces. This symbol preserves literal tabs in header values.
pub(crate) const USER_AGENT_TAB: &str = "\u{2409}";

pub(crate) fn provider_studio_adapter_user_agent_display(
    i18n: &I18n,
    dialog: &ProviderStudioOverlay,
    adapter_id: &str,
) -> Option<String> {
    if !adapter_supports_user_agent(adapter_id) {
        return None;
    }
    let draft = &dialog.draft;
    let user_agent = provider_studio_custom_user_agent(draft, adapter_id).unwrap_or_else(|| {
        if draft
            .adapters
            .get(adapter_id)
            .and_then(|adapter| adapter.configured_user_agent.as_ref())
            .is_some_and(|configured| configured.has_extra_user_agent_header)
        {
            "extra_headers"
        } else {
            agena_domain::AGENA_USER_AGENT
        }
    });
    Some(i18n.text_args(
        "provider-user-agent-row",
        &agena_tui::fl_args!("user_agent" => user_agent.replace('\t', USER_AGENT_TAB)),
    ))
}

use agena_api::management::provider::{
    ProviderAvailabilityStatus, ProviderStudioSaveResult, ProviderStudioValidationField,
    ProviderStudioValidationProblem,
};
use agena_provider::adapter_supports_user_agent;

use crate::app_backend::ProviderStudioSaveFailure;
use crate::provider_studio::provider_selection::provider_studio_custom_user_agent;
use crate::{
    I18n, ProviderModelResource, ProviderStudioOverlay, join_inline_segments,
    provider_studio_adapter_selectable, ui_text,
};

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn provider_studio_messages_resolve_in_every_locale() {
        let mut keys = BTreeSet::from([
            "overlay-settings-section-runtime-session-summary",
            "overlay-settings-section-runtime-session-description",
            "context-help-summary-provider",
            "provider-field-user-agent",
            "provider-user-agent-row",
            "provider-user-agent-title",
            "provider-user-agent-prompt",
            "provider-user-agent-extra-header-prompt",
            "context-help-tip-provider-user-agent",
            "overlay-provider-studio-footer",
            "overlay-provider-studio-edit-footer",
            "flash-provider-save-error-required-field",
            "flash-provider-save-error-unsupported-adapter-user-agent",
            "flash-provider-save-error-invalid-user-agent",
            "flash-provider-save-error-rename-requires-provider-save",
            "flash-provider-save-error-auth-adapters",
            "flash-provider-save-error-api-base-url",
            "flash-provider-save-error-gitlab-token",
            "flash-provider-save-error-auth-base-url",
            "flash-provider-save-error-auth-service-key-env",
            "flash-provider-save-error-bedrock-key-pair",
        ]);
        let prefixes = [
            "overlay-provider-studio-",
            "provider-studio-",
            "flash-provider-studio-",
            "flash-provider-save-",
            "flash-provider-delete-",
            "flash-provider-auth-",
            "provider-field-",
            "provider-model-",
            "provider-auth-",
            "provider-api-key-",
            "provider-adapter-",
            "provider-issuer-",
            "provider-user-agent-",
            "context-help-key-provider-",
            "context-help-tip-provider-",
        ];
        // The English catalog supplies the message IDs. Each locale formats them in its own bundle.
        keys.extend(
            include_str!("../../agena-tui/locales/en-US/main.ftl")
                .lines()
                .filter_map(|line| line.split_once(" =").map(|(key, _)| key))
                .filter(|key| prefixes.iter().any(|prefix| key.starts_with(prefix))),
        );
        let args = agena_tui::fl_args!(
            "adapter" => "openai_responses",
            "adapters" => "openai_responses",
            "auth" => "api",
            "code" => "example-code",
            "count" => 1,
            "error" => "test error",
            "field" => "User-Agent",
            "issuer" => "openai_chatgpt",
            "listed" => 1,
            "matched" => 1,
            "model" => "test-model",
            "provider" => "test-provider",
            "providers" => "test-provider",
            "reason" => "credential missing",
            "seconds" => 1,
            "state" => "test-state",
            "supported" => "openai_responses",
            "url" => "https://example.com",
            "user_agent" => agena_domain::AGENA_USER_AGENT,
        );
        for &(locale, _) in agena_tui::i18n::SUPPORTED_LOCALES {
            let i18n = I18n::resolve(Some(locale), None);
            assert_eq!(i18n.locale_tag(), locale);
            for &key in &keys {
                let text = i18n
                    .try_text_args_in_locale(key, &args)
                    .unwrap_or_else(|| panic!("{locale} could not resolve {key}"));
                assert!(!text.is_empty(), "{locale} has an empty {key}");
                if matches!(
                    key,
                    "provider-user-agent-prompt" | "provider-user-agent-row"
                ) {
                    assert!(
                        text.contains(agena_domain::AGENA_USER_AGENT),
                        "{locale} {key}"
                    );
                }
            }
        }
    }
}
