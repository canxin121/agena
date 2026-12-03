impl App {
    pub(crate) fn settings_field_choice_items(
        &self,
        field: &SettingsFieldSpec,
    ) -> Option<Vec<ChoiceItem>> {
        match field.path.as_str() {
            "ui.locale" => Some(
                SUPPORTED_LOCALES
                    .iter()
                    .map(|(code, detail)| choice_item(*code, *detail))
                    .collect(),
            ),
            "ui.tui.color_scheme" => Some(
                [
                    ("auto", "settings-choice-tui-color-scheme-auto"),
                    ("dark", "settings-choice-tui-color-scheme-dark"),
                    ("light", "settings-choice-tui-color-scheme-light"),
                ]
                .into_iter()
                .map(|(value, detail_key)| choice_item(value, ui_text::t(&self.i18n, detail_key)))
                .collect(),
            ),
            "ui.tui.theme" => Some(
                crate::app_backend::plugin_effects::plugin_theme_palettes(&self.application)
                    .into_iter()
                    .map(|theme| choice_item(theme.id, theme.display_name))
                    .collect(),
            ),
            "ui.tui.graphics" => Some(
                [
                    ("auto", "settings-choice-tui-graphics-auto"),
                    ("native", "settings-choice-tui-graphics-native"),
                    ("unicode", "settings-choice-tui-graphics-unicode"),
                ]
                .into_iter()
                .map(|(value, detail_key)| choice_item(value, ui_text::t(&self.i18n, detail_key)))
                .collect(),
            ),
            "tracing.filter" | "tracing.database" | "tracing.adapter" => Some(
                ["off", "error", "warn", "info", "debug", "trace"]
                    .into_iter()
                    .map(|level| {
                        choice_item(
                            level,
                            ui_text::t(&self.i18n, "settings-choice-log-level-detail"),
                        )
                    })
                    .collect(),
            ),
            "sandbox" | "resource_guard" => Some(boolean_choice_items(
                crate::settings_field_display_description(&self.i18n, field).as_str(),
            )),
            "session.compaction.auto" => Some(boolean_choice_items(
                ui_text::t(
                    &self.i18n,
                    "settings-field-session-compaction-auto-description",
                )
                .as_str(),
            )),
            "ui.transcript.activity.default_expanded" => Some(boolean_choice_items(
                ui_text::t(
                    &self.i18n,
                    "settings-field-activity-default-expanded-description",
                )
                .as_str(),
            )),
            path if path.starts_with("ui.transcript.tools.overrides.") => {
                Some(boolean_choice_items(
                    ui_text::t(&self.i18n, "settings-field-activity-tool-description").as_str(),
                ))
            }
            path if path.starts_with("ui.transcript.activity.kinds.") => {
                Some(boolean_choice_items(
                    ui_text::t(&self.i18n, "settings-field-activity-kind-description").as_str(),
                ))
            }
            _ => None,
        }
    }

    pub(crate) fn settings_field_choice_overlay_style(
        field: &SettingsFieldSpec,
    ) -> agena_tui::choice::ChoicePresentationStyle {
        match field.path.as_str() {
            "ui.locale"
            | "ui.tui.color_scheme"
            | "ui.tui.graphics"
            | "tracing.filter"
            | "tracing.database"
            | "tracing.adapter"
            | "sandbox"
            | "resource_guard"
            | "session.compaction.auto"
            | "ui.transcript.activity.default_expanded" => {
                agena_tui::choice::ChoicePresentationStyle::SelectOnly
            }
            "ui.tui.theme" => agena_tui::choice::ChoicePresentationStyle::SearchableSelect,
            path if path.starts_with("ui.transcript.activity.kinds.")
                || path.starts_with("ui.transcript.tools.overrides.") =>
            {
                agena_tui::choice::ChoicePresentationStyle::SelectOnly
            }
            _ => agena_tui::choice::ChoicePresentationStyle::Searchable,
        }
    }

    pub(crate) fn provider_studio_field_choice_items(
        &self,
        dialog: &ProviderStudioOverlay,
        field: ProviderStudioField,
    ) -> Option<Vec<ChoiceItem>> {
        match field {
            ProviderStudioField::AuthMethod => Some(
                dialog
                    .auth_methods
                    .iter()
                    .map(|method| {
                        choice_item_with_value(
                            auth_method_label(method),
                            method.id.to_string(),
                            &method.description,
                        )
                    })
                    .collect(),
            ),
            ProviderStudioField::Enabled => Some(boolean_choice_items("")),
            ProviderStudioField::AuthConfig(index) => provider_studio_config_field(dialog, index)
                .and_then(|node| auth_setting_choices(&self.i18n, node)),
            _ => None,
        }
    }

    pub(crate) fn provider_model_config_field_choice_items(
        &self,
        _dialog: &ProviderStudioOverlay,
        field: ProviderModelConfigField,
    ) -> Option<Vec<ChoiceItem>> {
        match field {
            ProviderModelConfigField::Enabled => Some(boolean_choice_items(
                ui_text::t(&self.i18n, "provider-model-enabled-detail").as_str(),
            )),
            ProviderModelConfigField::NativeCompaction => Some(boolean_choice_items(
                ui_text::t(&self.i18n, "provider-model-native-compaction-detail").as_str(),
            )),
            ProviderModelConfigField::AgenaToolMode => Some(vec![
                choice_item_with_value(
                    ui_text::t(&self.i18n, "agena-tool-mode-provider-protocol-label"),
                    "provider_protocol",
                    ui_text::t(&self.i18n, "agena-tool-mode-provider-protocol-detail"),
                ),
                choice_item_with_value(
                    ui_text::t(&self.i18n, "agena-tool-mode-disabled-label"),
                    "disabled",
                    ui_text::t(&self.i18n, "agena-tool-mode-disabled-detail"),
                ),
            ]),
            ProviderModelConfigField::Lifecycle => Some(
                [
                    "active",
                    "preview",
                    "beta",
                    "alpha",
                    "experimental",
                    "deprecated",
                ]
                .into_iter()
                .map(|value| {
                    choice_item(
                        value,
                        ui_text::t(&self.i18n, "provider-model-lifecycle-detail"),
                    )
                })
                .collect(),
            ),
            ProviderModelConfigField::ModelId
            | ProviderModelConfigField::DisplayName
            | ProviderModelConfigField::ContextWindowTokens
            | ProviderModelConfigField::MaxInputTokens
            | ProviderModelConfigField::MaxOutputTokens
            | ProviderModelConfigField::InputModalities
            | ProviderModelConfigField::Features
            | ProviderModelConfigField::OutputModalities
            | ProviderModelConfigField::ThinkingModes
            | ProviderModelConfigField::SpeedModes
            | ProviderModelConfigField::Description => None,
        }
    }

    pub(crate) fn provider_model_config_field_choice_overlay_style(
        field: ProviderModelConfigField,
    ) -> agena_tui::choice::ChoicePresentationStyle {
        match field {
            ProviderModelConfigField::Enabled
            | ProviderModelConfigField::NativeCompaction
            | ProviderModelConfigField::AgenaToolMode => {
                agena_tui::choice::ChoicePresentationStyle::SelectOnly
            }
            ProviderModelConfigField::Lifecycle => {
                agena_tui::choice::ChoicePresentationStyle::Searchable
            }
            ProviderModelConfigField::ModelId
            | ProviderModelConfigField::DisplayName
            | ProviderModelConfigField::ContextWindowTokens
            | ProviderModelConfigField::MaxInputTokens
            | ProviderModelConfigField::MaxOutputTokens
            | ProviderModelConfigField::InputModalities
            | ProviderModelConfigField::Features
            | ProviderModelConfigField::OutputModalities
            | ProviderModelConfigField::ThinkingModes
            | ProviderModelConfigField::SpeedModes
            | ProviderModelConfigField::Description => {
                agena_tui::choice::ChoicePresentationStyle::Searchable
            }
        }
    }
}
use crate::{
    App, ChoiceItem, ProviderModelConfigField, ProviderStudioField, ProviderStudioOverlay,
    SUPPORTED_LOCALES, SettingsFieldSpec, auth_method_label, auth_setting_choices,
    boolean_choice_items, choice_item, choice_item_with_value, provider_studio_config_field,
    ui_text,
};
