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
            "sandbox" | "resource_guard" | "runtime.providers.client_versions.auto_update" => {
                Some(boolean_choice_items(
                    crate::settings_field_display_description(&self.i18n, field).as_str(),
                ))
            }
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
            | "runtime.providers.client_versions.auto_update"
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
            ProviderStudioField::AuthMode => Some(vec![
                choice_item(
                    "none",
                    ui_text::t(&self.i18n, "provider-auth-mode-none-detail"),
                ),
                choice_item(
                    "api",
                    ui_text::t(&self.i18n, "provider-auth-mode-api-detail"),
                ),
                choice_item(
                    "credential",
                    ui_text::t(&self.i18n, "provider-auth-mode-credential-detail"),
                ),
            ]),
            ProviderStudioField::AuthSubtype => match dialog.draft.auth_kind {
                ProviderDraftAuthKind::ApiPending
                | ProviderDraftAuthKind::Api
                | ProviderDraftAuthKind::ClineApi
                | ProviderDraftAuthKind::Gitlab
                | ProviderDraftAuthKind::BedrockSigv4 => Some(vec![
                    choice_item(
                        "custom",
                        ui_text::t(&self.i18n, "provider-auth-subtype-custom-detail"),
                    ),
                    choice_item(
                        "cline_api",
                        ui_text::t(&self.i18n, "provider-auth-subtype-cline-api-detail"),
                    ),
                    choice_item(
                        "gitlab_api",
                        ui_text::t(&self.i18n, "provider-auth-subtype-gitlab-api-detail"),
                    ),
                    choice_item(
                        "bedrock_sigv4",
                        ui_text::t(&self.i18n, "provider-auth-subtype-bedrock-detail"),
                    ),
                ]),
                ProviderDraftAuthKind::Credential(_) => Some(vec![
                    choice_item(
                        "openai_chatgpt",
                        ui_text::t(&self.i18n, "provider-issuer-openai-chatgpt-detail"),
                    ),
                    choice_item(
                        "github_copilot",
                        ui_text::t(&self.i18n, "provider-issuer-github-copilot-detail"),
                    ),
                    choice_item(
                        "gitlab",
                        ui_text::t(&self.i18n, "provider-issuer-gitlab-detail"),
                    ),
                    choice_item(
                        "google_adc",
                        ui_text::t(&self.i18n, "provider-issuer-google-adc-detail"),
                    ),
                    choice_item(
                        "sap_ai_core",
                        ui_text::t(&self.i18n, "provider-issuer-sap-ai-core-detail"),
                    ),
                ]),
                ProviderDraftAuthKind::Unset | ProviderDraftAuthKind::None => None,
            },
            ProviderStudioField::AuthLoginMethod => {
                let items = match dialog.draft.auth_kind.credential_issuer() {
                    Some(CredentialIssuer::OpenaiChatgpt) => vec![
                        choice_item(
                            "device",
                            ui_text::t(&self.i18n, "provider-auth-login-kind-device-detail"),
                        ),
                        choice_item(
                            "browser",
                            ui_text::t(&self.i18n, "provider-auth-login-kind-browser-detail"),
                        ),
                    ],
                    Some(CredentialIssuer::GithubCopilot) => vec![choice_item(
                        "device",
                        ui_text::t(&self.i18n, "provider-auth-login-kind-device-detail"),
                    )],
                    Some(CredentialIssuer::Gitlab) => vec![choice_item(
                        "browser",
                        ui_text::t(&self.i18n, "provider-auth-login-kind-browser-detail"),
                    )],
                    Some(CredentialIssuer::GoogleAdc | CredentialIssuer::SapAiCore) | None => {
                        Vec::new()
                    }
                };
                (!items.is_empty()).then_some(items)
            }
            ProviderStudioField::InstanceUrl => Some(vec![choice_item(
                "https://gitlab.com",
                ui_text::t(&self.i18n, "provider-instance-url-gitlab-detail"),
            )]),
            ProviderStudioField::RedirectUri => Some(vec![choice_item(
                "http://localhost:1455/auth/callback",
                ui_text::t(&self.i18n, "provider-redirect-local-copy-detail"),
            )]),
            ProviderStudioField::Region => Some(
                AWS_REGION_CHOICES
                    .iter()
                    .map(|region| {
                        choice_item(
                            *region,
                            ui_text::t(&self.i18n, "provider-region-choice-detail"),
                        )
                    })
                    .collect(),
            ),
            ProviderStudioField::Profile => Some(provider_studio_profile_choice_items(
                &self.i18n,
                &self.application,
            )),
            ProviderStudioField::ApiKeySource => Some(vec![
                choice_item(
                    "inline",
                    ui_text::t(&self.i18n, "provider-api-key-source-inline-detail"),
                ),
                choice_item(
                    "env",
                    ui_text::t(&self.i18n, "provider-api-key-source-env-detail"),
                ),
            ]),
            ProviderStudioField::ApiKeyValue
                if matches!(
                    dialog.draft.auth.secret_source_kind,
                    ProviderDraftSecretSourceKind::Env
                ) =>
            {
                Some(provider_studio_api_key_env_choice_items(&self.i18n))
            }
            ProviderStudioField::ApiKeyValue => None,
            ProviderStudioField::ServiceKeyEnv => Some(vec![choice_item(
                "AICORE_SERVICE_KEY",
                ui_text::t(&self.i18n, "provider-service-key-env-detail"),
            )]),
            _ => None,
        }
    }

    pub(crate) fn open_provider_studio_adapter_identity_choice(
        &mut self,
        draft: &ProviderConfigDraft,
        adapter_id: String,
    ) {
        let profiles = provider_studio_adapter_identity_profiles(draft, &adapter_id);
        let Some(default) = profiles.first() else {
            return;
        };
        let configured = draft.configured_adapter_identities.get(&adapter_id);
        let current = match draft.adapter_identities.get(&adapter_id) {
            Some(ProviderDraftAdapterIdentityEdit::Default) => "default",
            Some(ProviderDraftAdapterIdentityEdit::Preset { profile }) => profile.as_str(),
            Some(ProviderDraftAdapterIdentityEdit::Custom { .. }) => "custom",
            None => match configured {
                Some(identity) if identity.user_agent.is_some() => "custom",
                Some(identity) => identity.client_identity.map_or("default", |p| p.as_str()),
                None => "default",
            },
        };
        let mut items = vec![choice_item_with_value(
            self.i18n.text_args(
                "provider-client-identity-default",
                &agena_tui::fl_args!("profile" => provider_client_identity_profile_label(&self.i18n, *default)),
            ),
            "default",
            "",
        )];
        items.extend(profiles.iter().map(|profile| {
            choice_item_with_value(
                provider_client_identity_profile_label(&self.i18n, *profile),
                profile.as_str(),
                "",
            )
        }));
        items.push(choice_item_with_value(
            self.i18n.text("provider-client-identity-custom"),
            "custom",
            "",
        ));
        let mut prompt = self.i18n.text_args(
            "provider-client-identity-prompt",
            &agena_tui::fl_args!("adapter" => adapter_id),
        );
        if configured.is_some_and(|identity| identity.has_extra_user_agent_header) {
            prompt.push('\n');
            prompt.push_str(&self.i18n.text("provider-client-identity-extra-header"));
        }
        self.open_choice_overlay(self.build_choice_overlay(
            self.i18n.text("provider-field-client-identity"),
            prompt,
            Some(current.to_owned()),
            items,
            ChoiceOverlayAction::ProviderStudioAdapterIdentity { adapter_id },
            false,
            ChoicePresentationStyle::SelectOnly,
        ));
    }

    pub(crate) fn provider_studio_field_choice_overlay_style(
        field: ProviderStudioField,
    ) -> agena_tui::choice::ChoicePresentationStyle {
        match field {
            ProviderStudioField::AuthMode
            | ProviderStudioField::AuthSubtype
            | ProviderStudioField::AuthLoginMethod
            | ProviderStudioField::InstanceUrl
            | ProviderStudioField::RedirectUri
            | ProviderStudioField::ApiKeySource
            | ProviderStudioField::ServiceKeyEnv => {
                agena_tui::choice::ChoicePresentationStyle::SelectOnly
            }
            ProviderStudioField::Region | ProviderStudioField::Profile => {
                agena_tui::choice::ChoicePresentationStyle::Searchable
            }
            _ => agena_tui::choice::ChoicePresentationStyle::Searchable,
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
use crate::app_provider_text::provider_client_identity_profile_label;
use crate::provider_studio::provider_selection::provider_studio_adapter_identity_profiles;
use crate::{
    AWS_REGION_CHOICES, App, ChoiceItem, ChoiceOverlayAction, CredentialIssuer,
    ProviderConfigDraft, ProviderDraftAuthKind, ProviderDraftSecretSourceKind,
    ProviderModelConfigField, ProviderStudioField, ProviderStudioOverlay, SUPPORTED_LOCALES,
    SettingsFieldSpec, boolean_choice_items, choice_item, choice_item_with_value,
    provider_studio_api_key_env_choice_items, provider_studio_profile_choice_items, ui_text,
};
use agena_provider::draft::ProviderDraftAdapterIdentityEdit;
use agena_tui::choice::ChoicePresentationStyle;
