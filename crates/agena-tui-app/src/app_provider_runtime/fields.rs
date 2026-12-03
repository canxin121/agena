impl App {
    pub(crate) fn activate_provider_studio_focus(&mut self, dialog: &mut ProviderStudioOverlay) {
        match dialog.selection.focus() {
            ProviderStudioFocus::Fields => {
                let fields = provider_studio_visible_fields(dialog);
                let Some(field) = fields.get(dialog.selection.top_selected()).copied() else {
                    return;
                };
                match field {
                    ProviderStudioField::Credentials => {
                        self.open_provider_studio_credentials(dialog)
                    }
                    ProviderStudioField::Settings => self.open_provider_studio_detail_page(dialog),
                    _ => self.activate_provider_studio_field_editor(dialog, field),
                }
            }
            ProviderStudioFocus::Adapters => {
                if let Some(adapter_id) = provider_studio_selected_adapter_id(dialog)
                    && adapter_supports_user_agent(&adapter_id)
                    && provider_studio_adapter_selectable(dialog, &adapter_id)
                {
                    self.open_provider_studio_user_agent_editor(dialog, adapter_id);
                }
            }
            ProviderStudioFocus::Models => {
                if let Some((adapter_id, model_id, provider_model)) =
                    provider_studio_selected_model_target(dialog)
                {
                    self.open_provider_studio_model_page(
                        dialog,
                        adapter_id,
                        model_id,
                        provider_model,
                    );
                }
            }
        }
    }

    pub(crate) fn commit_provider_studio_field(
        &mut self,
        dialog: &mut ProviderStudioOverlay,
        field: ProviderStudioField,
        value: String,
    ) -> UiResult<()> {
        let previous = dialog.draft.clone();
        let input = value.trim();
        match field {
            ProviderStudioField::ProviderId => dialog.draft.provider_id = input.to_owned(),
            ProviderStudioField::Enabled => {
                dialog.draft.enabled = input.parse().map_err(|_| {
                    UiFailure::message(self.i18n.text("flash-provider-studio-invalid-enabled"))
                })?;
            }
            ProviderStudioField::AuthMethod => {
                let method = dialog
                    .auth_methods
                    .iter()
                    .find(|method| method.id.as_ref() == input)
                    .ok_or_else(|| {
                        UiFailure::message(self.i18n.text("flash-provider-studio-method-missing"))
                    })?;
                if method.id != dialog.draft.auth.method {
                    dialog.draft.auth = ProviderDraftAuth {
                        method: method.id.clone(),
                        config: initial_auth_config(&method.config_schema),
                        credential_id: None,
                        credential_summary: None,
                    };
                    dialog.draft.adapters.retain(|id, adapter| {
                        if method.supports_protocol(id) {
                            return true;
                        }
                        adapter.user_agent_edit = None;
                        dialog.configured_adapter_ids.contains(id)
                    });
                    dialog.selected_model_keys.retain(|key| {
                        key.split_once('\u{1f}')
                            .is_some_and(|(id, _)| method.supports_protocol(id))
                    });
                }
            }
            ProviderStudioField::BaseUrl => {
                dialog.draft.endpoint.base_url = (!input.is_empty()).then(|| input.to_owned());
            }
            ProviderStudioField::OpenAiPath => {
                dialog.draft.endpoint.protocol_paths.openai = input.to_owned()
            }
            ProviderStudioField::AnthropicPath => {
                dialog.draft.endpoint.protocol_paths.anthropic = input.to_owned()
            }
            ProviderStudioField::GeminiPath => {
                dialog.draft.endpoint.protocol_paths.gemini = input.to_owned()
            }
            ProviderStudioField::Dialect => {
                dialog.draft.dialect = if input.is_empty() {
                    None
                } else {
                    Some(
                        serde_json::from_str::<AdapterDialectPatch>(input).map_err(|error| {
                            UiFailure::invalid_with_diagnostic(
                                self.i18n.text("flash-provider-studio-invalid-dialect"),
                                error,
                            )
                        })?,
                    )
                };
            }
            ProviderStudioField::AuthConfig(index) => {
                let node = provider_studio_config_field(dialog, index)
                    .cloned()
                    .ok_or_else(|| {
                        UiFailure::message(self.i18n.text("flash-provider-studio-method-missing"))
                    })?;
                edit_auth_setting(
                    &self.i18n,
                    &mut dialog.draft.auth.config,
                    &node,
                    &value,
                    true,
                )?;
            }
            ProviderStudioField::RequestTimeoutSecs | ProviderStudioField::ConnectTimeoutSecs => {
                let seconds = input
                    .parse::<u64>()
                    .ok()
                    .filter(|seconds| *seconds > 0)
                    .ok_or_else(|| {
                        UiFailure::message(self.i18n.text("flash-provider-studio-invalid-timeout"))
                    })?;
                if field == ProviderStudioField::RequestTimeoutSecs {
                    dialog.draft.network.request_timeout_secs = seconds;
                } else {
                    dialog.draft.network.connect_timeout_secs = seconds;
                }
            }
            ProviderStudioField::Credentials | ProviderStudioField::Settings => return Ok(()),
        }
        if dialog.draft != previous {
            dialog.mark_dirty();
            self.sync_provider_studio_shape(dialog);
        }
        Ok(())
    }

    pub(crate) fn toggle_provider_studio_selected_adapter(
        &mut self,
        dialog: &mut ProviderStudioOverlay,
    ) {
        let Some(adapter_id) = provider_studio_selected_adapter_id(dialog) else {
            return;
        };
        if !provider_studio_adapter_selectable(dialog, adapter_id.as_str()) {
            self.flash_warning(ui_text::t(
                &self.i18n,
                "flash-provider-studio-adapter-unavailable",
            ));
            return;
        }
        if !dialog.selected_adapter_ids.remove(adapter_id.as_str()) {
            dialog.selected_adapter_ids.insert(adapter_id);
        }
        dialog.mark_dirty();
        self.sync_provider_studio_shape(dialog);
    }

    pub(crate) fn toggle_provider_studio_selected_model(
        &mut self,
        dialog: &mut ProviderStudioOverlay,
    ) {
        let Some((adapter_id, model_id, _)) = provider_studio_selected_model_target(dialog) else {
            return;
        };
        let key = provider_studio_model_key(adapter_id.as_str(), model_id.as_str());
        if !dialog.selected_model_keys.remove(key.as_str()) {
            dialog.selected_model_keys.insert(key);
        }
        dialog.dirty = true;
    }
}
use crate::{
    App, ProviderStudioField, ProviderStudioFocus, ProviderStudioOverlay, UiFailure, UiResult,
    edit_auth_setting, initial_auth_config, provider_studio_adapter_selectable,
    provider_studio_config_field, provider_studio_model_key, provider_studio_selected_adapter_id,
    provider_studio_selected_model_target, provider_studio_visible_fields, ui_text,
};
use agena_provider::{AdapterDialectPatch, adapter_supports_user_agent, draft::ProviderDraftAuth};
