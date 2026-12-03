//! Field presentation for the provider and model editors.

use agena_plugin_contracts::SettingsNode;
use agena_provider::{
    AdapterDialectPatch, AgenaToolMode, AgenaToolsConfig, ResolvedProviderModelConfig,
};

use crate::provider_studio::provider_auth::{
    auth_method_label, auth_schema_fields, auth_setting_display, auth_setting_input,
    auth_setting_prompt, provider_studio_auth_method, provider_studio_credential_display,
    secret_setting,
};

pub(crate) fn provider_studio_visible_fields(
    dialog: &ProviderStudioOverlay,
) -> Vec<ProviderStudioField> {
    use ProviderStudioField::*;
    let mut fields = vec![ProviderId, Enabled, AuthMethod];
    if provider_studio_auth_method(dialog).is_some_and(|method| {
        !method.login_flows.is_empty()
            || dialog
                .auth_credentials
                .iter()
                .any(|credential| credential.method_id == method.id)
    }) || dialog.draft.auth.credential_id.is_some()
    {
        fields.push(Credentials);
    }
    fields.push(Settings);
    fields
}

pub(crate) fn provider_studio_detail_fields(
    dialog: &ProviderStudioOverlay,
) -> Vec<ProviderStudioField> {
    use ProviderStudioField::*;
    let mut fields = vec![
        BaseUrl,
        OpenAiPath,
        AnthropicPath,
        GeminiPath,
        RequestTimeoutSecs,
        ConnectTimeoutSecs,
        Dialect,
    ];
    if let Some(method) = provider_studio_auth_method(dialog)
        && !secret_setting(&method.config_schema.root)
    {
        fields.extend(
            auth_schema_fields(&method.config_schema)
                .iter()
                .enumerate()
                .filter(|(_, node)| !secret_setting(node))
                .map(|(index, _)| AuthConfig(index)),
        );
    }
    fields
}

pub(crate) fn provider_studio_config_field(
    dialog: &ProviderStudioOverlay,
    index: usize,
) -> Option<&SettingsNode> {
    let schema = &provider_studio_auth_method(dialog)?.config_schema;
    if secret_setting(&schema.root) {
        return None;
    }
    auth_schema_fields(schema)
        .get(index)
        .filter(|node| !secret_setting(node))
}

pub(crate) fn provider_studio_effective_dialect(
    dialog: &ProviderStudioOverlay,
) -> AdapterDialectPatch {
    match (
        provider_studio_auth_method(dialog).and_then(|method| method.dialect.as_ref()),
        &dialog.draft.dialect,
    ) {
        (Some(default), Some(patch)) => default.merge_over(patch),
        (default, patch) => patch.as_ref().or(default).cloned().unwrap_or_default(),
    }
}

pub(crate) fn provider_studio_field_label(
    i18n: &I18n,
    dialog: &ProviderStudioOverlay,
    field: ProviderStudioField,
) -> String {
    use ProviderStudioField::*;
    i18n.text(match field {
        ProviderId => "provider-field-provider-id",
        Enabled => "provider-model-field-enabled",
        AuthMethod => "provider-field-auth-method",
        Credentials => "provider-field-credentials",
        Settings => "provider-field-endpoint-settings",
        BaseUrl => "provider-field-base-url",
        OpenAiPath => "provider-field-openai-path",
        AnthropicPath => "provider-field-anthropic-path",
        GeminiPath => "provider-field-gemini-path",
        Dialect => "provider-field-dialect",
        RequestTimeoutSecs => "provider-field-request-timeout",
        ConnectTimeoutSecs => "provider-field-connect-timeout",
        AuthConfig(index) => {
            return provider_studio_config_field(dialog, index)
                .map(|node| node.title.clone())
                .unwrap_or_default();
        }
    })
}

pub(crate) fn provider_studio_field_prompt(
    i18n: &I18n,
    dialog: &ProviderStudioOverlay,
    field: ProviderStudioField,
) -> String {
    match field {
        ProviderStudioField::Dialect => i18n.text("overlay-provider-studio-dialect-input"),
        ProviderStudioField::AuthConfig(index) => provider_studio_config_field(dialog, index)
            .map(|node| auth_setting_prompt(i18n, node))
            .unwrap_or_default(),
        _ => i18n.text_args(
            "overlay-provider-studio-edit-prompt",
            &agena_tui::fl_args!("field" => provider_studio_field_label(i18n, dialog, field)),
        ),
    }
}

pub(crate) fn provider_studio_field_value(
    dialog: &ProviderStudioOverlay,
    field: ProviderStudioField,
) -> String {
    use ProviderStudioField::*;
    let draft = &dialog.draft;
    match field {
        ProviderId => draft.provider_id.clone(),
        Enabled => draft.enabled.to_string(),
        AuthMethod => draft.auth.method.to_string(),
        Credentials | Settings => String::new(),
        BaseUrl => draft.endpoint.base_url.clone().unwrap_or_default(),
        OpenAiPath => draft.endpoint.protocol_paths.openai.clone(),
        AnthropicPath => draft.endpoint.protocol_paths.anthropic.clone(),
        GeminiPath => draft.endpoint.protocol_paths.gemini.clone(),
        Dialect => draft
            .dialect
            .as_ref()
            .and_then(|dialect| serde_json::to_string_pretty(dialect).ok())
            .unwrap_or_default(),
        RequestTimeoutSecs => draft.network.request_timeout_secs.to_string(),
        ConnectTimeoutSecs => draft.network.connect_timeout_secs.to_string(),
        AuthConfig(index) => provider_studio_config_field(dialog, index)
            .map(|node| auth_setting_input(&draft.auth.config, node))
            .unwrap_or_default(),
    }
}

pub(crate) fn provider_studio_main_field_display(
    i18n: &I18n,
    dialog: &ProviderStudioOverlay,
    field: ProviderStudioField,
) -> String {
    use ProviderStudioField::*;
    let draft = &dialog.draft;
    let value = match field {
        AuthMethod if dialog.auth_catalog_request.is_some() && dialog.auth_methods.is_empty() => {
            i18n.text("overlay-picker-loading")
        }
        AuthMethod => provider_studio_auth_method(dialog)
            .map(auth_method_label)
            .unwrap_or_else(|| draft.auth.method.to_string()),
        Credentials => provider_studio_credential_display(i18n, dialog),
        Settings => i18n.text("overlay-provider-studio-settings-hint"),
        Enabled => i18n.text(if draft.enabled {
            "value-yes"
        } else {
            "value-no"
        }),
        AuthConfig(index) => provider_studio_config_field(dialog, index)
            .map(|node| auth_setting_display(i18n, &draft.auth.config, node))
            .unwrap_or_default(),
        BaseUrl => {
            let dialect = provider_studio_effective_dialect(dialog);
            if dialect.lock_base_url == Some(true) {
                dialect.default_base_url.unwrap_or_default()
            } else {
                draft
                    .endpoint
                    .base_url
                    .clone()
                    .or(dialect.default_base_url)
                    .unwrap_or_default()
            }
        }
        Dialect => i18n.text(if draft.dialect.is_some() {
            "overlay-provider-studio-dialect-custom"
        } else {
            "value-default"
        }),
        _ => provider_studio_field_value(dialog, field),
    };
    if value.is_empty() && !matches!(field, OpenAiPath | AnthropicPath | GeminiPath) {
        i18n.text("value-unset")
    } else {
        value
    }
}

pub(crate) fn provider_studio_field_editable(
    dialog: &ProviderStudioOverlay,
    field: ProviderStudioField,
) -> bool {
    match field {
        ProviderStudioField::AuthMethod => !dialog.auth_methods.is_empty(),
        ProviderStudioField::BaseUrl => {
            provider_studio_effective_dialect(dialog).lock_base_url != Some(true)
        }
        _ => true,
    }
}

pub(crate) fn provider_studio_model_key(adapter_id: &str, model_id: &str) -> String {
    format!("{adapter_id}\u{1f}{model_id}")
}

pub(crate) fn remove_provider_studio_model_from_dialog(
    dialog: &mut ProviderStudioOverlay,
    adapter_id: &str,
    model_id: &str,
) {
    if let Some(adapter_models) = dialog
        .adapter_models
        .iter_mut()
        .find(|adapter_models| adapter_models.adapter_id == adapter_id)
    {
        adapter_models.models.retain(|model| model.id != model_id);
    }
    dialog
        .selected_model_keys
        .remove(provider_studio_model_key(adapter_id, model_id).as_str());
    dialog
        .catalog_matches
        .remove(&provider_studio_model_key(adapter_id, model_id));
    dialog
        .catalog_selections
        .remove(&provider_studio_model_key(adapter_id, model_id));
    dialog.model_page = None;
    dialog.selection.clamp_right(
        provider_studio_selected_adapter_models(dialog)
            .map(|adapter| adapter.models.len())
            .unwrap_or_default(),
    );
}

pub(crate) fn remove_provider_studio_adapter_from_dialog(
    dialog: &mut ProviderStudioOverlay,
    adapter_id: &str,
) {
    dialog
        .adapter_models
        .retain(|adapter_models| adapter_models.adapter_id != adapter_id);
    dialog.configured_adapter_ids.remove(adapter_id);
    dialog.selected_adapter_ids.remove(adapter_id);
    dialog.draft.adapters.remove(adapter_id);
    let prefix = format!("{adapter_id}\u{1f}");
    dialog
        .selected_model_keys
        .retain(|key| !key.starts_with(prefix.as_str()));
    dialog
        .catalog_matches
        .retain(|key, _| !key.starts_with(prefix.as_str()));
    dialog
        .catalog_selections
        .retain(|key, _| !key.starts_with(prefix.as_str()));
    if dialog
        .model_page
        .as_ref()
        .is_some_and(|page| page.adapter_id == adapter_id)
    {
        dialog.model_page = None;
    }
    dialog.selection.clamp_right(
        provider_studio_selected_adapter_models(dialog)
            .map(|adapter| adapter.models.len())
            .unwrap_or_default(),
    );
}

const PROVIDER_MODEL_CONFIG_FIELDS: [ProviderModelConfigField; 15] = [
    ProviderModelConfigField::ModelId,
    ProviderModelConfigField::Enabled,
    ProviderModelConfigField::NativeCompaction,
    ProviderModelConfigField::AgenaToolMode,
    ProviderModelConfigField::DisplayName,
    ProviderModelConfigField::Lifecycle,
    ProviderModelConfigField::ContextWindowTokens,
    ProviderModelConfigField::MaxInputTokens,
    ProviderModelConfigField::MaxOutputTokens,
    ProviderModelConfigField::Features,
    ProviderModelConfigField::InputModalities,
    ProviderModelConfigField::OutputModalities,
    ProviderModelConfigField::ThinkingModes,
    ProviderModelConfigField::SpeedModes,
    ProviderModelConfigField::Description,
];

pub(crate) fn provider_model_config_fields() -> &'static [ProviderModelConfigField] {
    &PROVIDER_MODEL_CONFIG_FIELDS
}

pub(crate) fn provider_model_config_draft_from_value(
    model_id: &str,
    value: JsonValue,
) -> crate::UiResult<ProviderModelConfigDraft> {
    let overlay = serde_json::from_value::<ResolvedProviderModelConfig>(value)
        .map_err(crate::UiFailure::internal)?;
    Ok(provider_model_config_draft_from_overlay(model_id, overlay))
}

pub(crate) fn provider_model_config_draft_from_overlay(
    model_id: &str,
    overlay: ResolvedProviderModelConfig,
) -> ProviderModelConfigDraft {
    let definition = overlay.definition;
    ProviderModelConfigDraft {
        model_id: model_id.to_owned(),
        enabled: overlay.enabled,
        native_compaction: overlay.native_compaction,
        compaction: overlay.compaction,
        catalog_model_id: definition.catalog_model_id.clone(),
        agena_tool_mode: overlay.agena_tools.mode,
        agena_tool_mode_configured: overlay.agena_tools.configured_mode().is_some(),
        display_name: definition.display_name.clone().unwrap_or_default(),
        lifecycle: definition
            .lifecycle
            .map(model_lifecycle_token)
            .unwrap_or_default(),
        context_window_tokens: definition
            .context_window_tokens
            .map(|value| value.to_string())
            .unwrap_or_default(),
        max_input_tokens: definition
            .max_input_tokens
            .map(|value| value.to_string())
            .unwrap_or_default(),
        max_output_tokens: definition
            .max_output_tokens
            .map(|value| value.to_string())
            .unwrap_or_default(),
        input_modalities: definition
            .capabilities
            .input
            .as_ref()
            .map(|patch| patch.supported().iter().map(ToString::to_string).collect())
            .unwrap_or_default(),
        features: definition
            .capabilities
            .features
            .as_ref()
            .map(|patch| patch.supported().iter().map(ToString::to_string).collect())
            .unwrap_or_default(),
        output_modalities: definition.output_modalities.join(", "),
        supported_thinking_modes: definition.thinking_modes.keys().cloned().collect(),
        supported_speed_modes: definition.speed_modes.keys().cloned().collect(),
        description: definition.description.clone().unwrap_or_default(),
        definition,
    }
}

pub(crate) fn apply_provider_model_config_supported_modes(
    provider_model: Option<&ProviderModelResource>,
    draft: &mut ProviderModelConfigDraft,
) {
    let Some(provider_model) = provider_model else {
        return;
    };
    if !draft.agena_tool_mode_configured {
        draft.agena_tool_mode = draft
            .definition
            .capabilities
            .feature_support(agena_provider::ModelCapabilityFeature::ToolCalling)
            .map(|support| AgenaToolMode::from_tool_calling_support(Some(support)))
            .unwrap_or_else(|| {
                if provider_model.capabilities.tool_calling
                    == agena_api::resource::CapabilitySupportResource::Unsupported
                {
                    AgenaToolMode::Disabled
                } else {
                    AgenaToolMode::default()
                }
            });
    }
    // Selectors come from `preset` when set, otherwise from the request
    // shape (effort name / `off`), matching the domain's `selector()`. Live
    // models (e.g. cpa's deepseek-v4) advertise effort modes with `preset`
    // unset, so deriving the selector here keeps the detail panel in sync
    // with what the mode selector offers.
    draft.supported_thinking_modes = provider_model
        .thinking_modes
        .iter()
        .filter_map(|mode| mode.selector().map(std::borrow::Cow::into_owned))
        .collect();
    draft.supported_speed_modes = provider_model.speed_modes.keys().cloned().collect();
}

pub(crate) fn provider_model_config_draft_to_model_value(
    draft: &ProviderModelConfigDraft,
) -> std::result::Result<(String, JsonValue), String> {
    let model_id = draft.model_id.trim();
    if model_id.is_empty() {
        return Err("model id is required".to_owned());
    }

    let input_supported = draft
        .input_modalities
        .iter()
        .filter_map(|value| parse_model_input_modality(value.as_str()))
        .collect();
    let input_unsupported = draft
        .definition
        .capabilities
        .input
        .as_ref()
        .map(|patch| patch.unsupported().to_vec())
        .unwrap_or_default();
    let features_supported = draft
        .features
        .iter()
        .filter_map(|value| parse_model_capability_feature(value.as_str()))
        .collect();
    let features_unsupported = draft
        .definition
        .capabilities
        .features
        .as_ref()
        .map(|patch| patch.unsupported().to_vec())
        .unwrap_or_default();
    let mut definition = draft.definition.clone();
    definition.lifecycle = parse_optional_model_lifecycle(draft.lifecycle.as_str())?;
    definition.context_window_tokens = parse_optional_u32_field(
        draft.context_window_tokens.as_str(),
        "context_window_tokens",
    )?;
    definition.max_input_tokens =
        parse_optional_u32_field(draft.max_input_tokens.as_str(), "max_input_tokens")?;
    definition.max_output_tokens =
        parse_optional_u32_field(draft.max_output_tokens.as_str(), "max_output_tokens")?;
    definition.display_name = trimmed_owned_local(draft.display_name.as_str());
    definition.description = trimmed_owned_local(draft.description.as_str());
    definition.output_modalities = split_csv_tokens(draft.output_modalities.as_str());
    definition.catalog_model_id = draft.catalog_model_id.clone();
    definition.capabilities.input =
        agena_provider::CapabilitySelectionPatch::optional_from_supported_unsupported(
            input_supported,
            input_unsupported,
        );
    definition.capabilities.features =
        agena_provider::CapabilitySelectionPatch::optional_from_supported_unsupported(
            features_supported,
            features_unsupported,
        );
    let overlay = ResolvedProviderModelConfig {
        enabled: draft.enabled,
        native_compaction: draft.native_compaction,
        compaction: draft.compaction,
        agena_tools: if draft.agena_tool_mode_configured {
            AgenaToolsConfig::from_mode(draft.agena_tool_mode)
        } else {
            AgenaToolsConfig::from_tool_calling_support(
                definition
                    .capabilities
                    .feature_support(agena_provider::ModelCapabilityFeature::ToolCalling),
            )
        },
        definition,
    };

    let value = provider_model_overlay_to_json_local(overlay)?;
    Ok((model_id.to_owned(), value))
}

pub(crate) fn provider_model_config_field_label(
    i18n: &I18n,
    field: ProviderModelConfigField,
) -> String {
    ui_text::t(i18n, provider_model_config_field_label_key(field))
}

pub(crate) fn provider_model_config_field_prompt(
    i18n: &I18n,
    field: ProviderModelConfigField,
) -> String {
    i18n.text_args(
        "overlay-provider-studio-model-field-prompt",
        &agena_tui::fl_args!("field" => provider_model_config_field_label(i18n, field)),
    )
}

pub(crate) fn provider_model_config_field_value(
    draft: &ProviderModelConfigDraft,
    field: ProviderModelConfigField,
) -> String {
    match field {
        ProviderModelConfigField::ModelId => draft.model_id.clone(),
        ProviderModelConfigField::Enabled => draft.enabled.to_string(),
        ProviderModelConfigField::NativeCompaction => draft.native_compaction.to_string(),
        ProviderModelConfigField::AgenaToolMode => match draft.agena_tool_mode {
            AgenaToolMode::ProviderProtocol => "provider_protocol".to_owned(),
            AgenaToolMode::Disabled => "disabled".to_owned(),
        },
        ProviderModelConfigField::DisplayName => draft.display_name.clone(),
        ProviderModelConfigField::Lifecycle => draft.lifecycle.clone(),
        ProviderModelConfigField::ContextWindowTokens => draft.context_window_tokens.clone(),
        ProviderModelConfigField::MaxInputTokens => draft.max_input_tokens.clone(),
        ProviderModelConfigField::MaxOutputTokens => draft.max_output_tokens.clone(),
        ProviderModelConfigField::Features => draft
            .features
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join(", "),
        ProviderModelConfigField::InputModalities => draft
            .input_modalities
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join(", "),
        ProviderModelConfigField::OutputModalities => draft.output_modalities.clone(),
        ProviderModelConfigField::ThinkingModes => {
            let mut names = draft.supported_thinking_modes.iter().collect::<Vec<_>>();
            names.sort_by(|left, right| {
                let left =
                    provider_studio_runtime_thinking_mode(left, &draft.definition.thinking_modes);
                let right =
                    provider_studio_runtime_thinking_mode(right, &draft.definition.thinking_modes);
                agena_domain::compare_thinking_mode_strength(&left, &right)
            });
            names.into_iter().cloned().collect::<Vec<_>>().join(", ")
        }
        ProviderModelConfigField::SpeedModes => draft
            .supported_speed_modes
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join(", "),
        ProviderModelConfigField::Description => draft.description.clone(),
    }
}

fn provider_studio_runtime_thinking_mode(
    selector: &str,
    configured: &agena_provider::ConfiguredModelModeMap<
        agena_provider::ConfiguredModelThinkingMode,
    >,
) -> agena_domain::ModelThinkingMode {
    let configured = configured.get(selector);
    configured
        .map(|mode| agena_provider::configured_thinking_mode_to_model(selector, mode))
        .unwrap_or_else(|| agena_domain::ModelThinkingMode {
            preset: Some(selector.to_owned()),
            ..Default::default()
        })
}

pub(crate) fn provider_model_config_field_display(
    i18n: &I18n,
    draft: &ProviderModelConfigDraft,
    field: ProviderModelConfigField,
) -> String {
    let value = provider_model_config_field_value(draft, field);
    if value.trim().is_empty() {
        ui_text::t(i18n, "value-unset")
    } else if field == ProviderModelConfigField::AgenaToolMode {
        let key = match draft.agena_tool_mode {
            AgenaToolMode::ProviderProtocol => "agena-tool-mode-provider-protocol-label",
            AgenaToolMode::Disabled => "agena-tool-mode-disabled-label",
        };
        ui_text::t(i18n, key)
    } else {
        value
    }
}

pub(crate) fn provider_model_config_field_editable(field: ProviderModelConfigField) -> bool {
    !matches!(
        field,
        ProviderModelConfigField::ModelId
            | ProviderModelConfigField::ThinkingModes
            | ProviderModelConfigField::SpeedModes
    )
}

pub(crate) fn commit_provider_model_config_field(
    draft: &mut ProviderModelConfigDraft,
    field: ProviderModelConfigField,
    value: String,
) -> std::result::Result<(), String> {
    match field {
        ProviderModelConfigField::ModelId => {
            let value = value.trim();
            if value.is_empty() {
                return Err("model id is required".to_owned());
            }
            draft.model_id = value.to_owned();
        }
        ProviderModelConfigField::Enabled => {
            draft.enabled = parse_bool_token(value.as_str())?;
        }
        ProviderModelConfigField::NativeCompaction => {
            draft.native_compaction = parse_bool_token(value.as_str())?;
        }
        ProviderModelConfigField::AgenaToolMode => {
            draft.agena_tool_mode = match value.trim() {
                "provider_protocol" => AgenaToolMode::ProviderProtocol,
                "disabled" => AgenaToolMode::Disabled,
                other => return Err(format!("unsupported Agena tool mode `{other}`")),
            };
            draft.agena_tool_mode_configured = true;
        }
        ProviderModelConfigField::DisplayName => draft.display_name = value,
        ProviderModelConfigField::Lifecycle => {
            parse_optional_model_lifecycle(value.as_str())?;
            draft.lifecycle = value.trim().to_owned();
        }
        ProviderModelConfigField::ContextWindowTokens => {
            parse_optional_u32_field(value.as_str(), "context_window_tokens")?;
            draft.context_window_tokens = value.trim().to_owned();
        }
        ProviderModelConfigField::MaxInputTokens => {
            parse_optional_u32_field(value.as_str(), "max_input_tokens")?;
            draft.max_input_tokens = value.trim().to_owned();
        }
        ProviderModelConfigField::MaxOutputTokens => {
            parse_optional_u32_field(value.as_str(), "max_output_tokens")?;
            draft.max_output_tokens = value.trim().to_owned();
        }
        ProviderModelConfigField::InputModalities => {
            draft.input_modalities = parse_model_input_modality_set(value.as_str())?;
        }
        ProviderModelConfigField::Features => {
            draft.features = parse_model_capability_feature_set(value.as_str())?;
        }
        ProviderModelConfigField::OutputModalities => {
            draft.output_modalities = split_csv_tokens(value.as_str()).join(", ");
        }
        ProviderModelConfigField::Description => draft.description = value,
        ProviderModelConfigField::ThinkingModes | ProviderModelConfigField::SpeedModes => {}
    }
    Ok(())
}
use crate::{
    I18n, JsonValue, ProviderModelConfigDraft, ProviderModelConfigField, ProviderModelResource,
    ProviderStudioField, ProviderStudioOverlay, provider_studio_selected_adapter_models, ui_text,
};
use agena_tui_provider_studio::provider_model_helpers::*;
