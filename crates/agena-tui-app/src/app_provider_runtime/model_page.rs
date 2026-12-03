impl App {
    pub(crate) fn add_provider_studio_manual_model(
        &mut self,
        dialog: &mut ProviderStudioOverlay,
        adapter_id: String,
        model_id: String,
    ) -> UiResult<()> {
        let model_id = model_id.trim();
        if model_id.is_empty() {
            return Err(crate::UiFailure::message(ui_text::t(
                &self.i18n,
                "flash-provider-studio-model-id-required",
            )));
        }
        if !dialog.selected_adapter_ids.contains(adapter_id.as_str()) {
            return Err(crate::UiFailure::message(ui_text::t(
                &self.i18n,
                "flash-provider-studio-adapter-not-enabled",
            )));
        }
        if !dialog
            .adapter_models
            .iter()
            .any(|adapter_models| adapter_models.adapter_id == adapter_id)
        {
            dialog.adapter_models.push(ProviderAdapterModelsResource {
                adapter_id: adapter_id.clone(),
                enabled: true,
                resolved_base_url: None,
                models: Vec::new(),
                failure: None,
            });
        }
        let adapter_index = dialog
            .adapter_models
            .iter()
            .position(|adapter_models| adapter_models.adapter_id == adapter_id)
            .expect("adapter models entry must exist");
        if !dialog.adapter_models[adapter_index]
            .models
            .iter()
            .any(|model| model.id == model_id)
        {
            dialog.adapter_models[adapter_index]
                .models
                .push(ProviderModelResource::configured(
                    adapter_id.as_str(),
                    model_id,
                ));
            dialog.adapter_models[adapter_index]
                .models
                .sort_by(|left, right| left.id.cmp(&right.id));
        }
        let selected_model_index = dialog.adapter_models[adapter_index]
            .models
            .iter()
            .position(|model| model.id == model_id)
            .unwrap_or_default();
        if let Some(left_index) = dialog
            .adapter_candidate_ids
            .iter()
            .position(|candidate| candidate == &adapter_id)
        {
            dialog.selection.set_left_selected(left_index);
        }
        dialog.selection.set_right_selected(selected_model_index);
        dialog
            .selected_model_keys
            .insert(provider_studio_model_key(adapter_id.as_str(), model_id));
        self.open_provider_studio_model_page(dialog, adapter_id, model_id.to_owned(), None);
        self.request_provider_studio_catalog_matches(dialog);
        Ok(())
    }

    pub(crate) fn activate_provider_studio_model_field_editor(
        &mut self,
        dialog: &mut ProviderStudioOverlay,
        field: ProviderModelConfigField,
    ) {
        if !provider_model_config_field_editable(field) {
            return;
        }
        if let Some(items) = self.provider_model_config_field_choice_items(dialog, field) {
            let current = dialog
                .model_page
                .as_ref()
                .map(|page| provider_model_config_field_value(&page.draft, field))
                .unwrap_or_default();
            let allow_clear = !matches!(
                field,
                ProviderModelConfigField::Enabled
                    | ProviderModelConfigField::NativeCompaction
                    | ProviderModelConfigField::AgenaToolMode
            );
            let current_value = if allow_clear && current.trim().is_empty() {
                None
            } else {
                Some(current)
            };
            self.open_choice_overlay(self.build_choice_overlay(
                ui_text::t(&self.i18n, "overlay-provider-studio-model-edit-title"),
                provider_model_config_field_prompt(&self.i18n, field),
                current_value,
                items,
                ChoiceOverlayAction::ProviderStudioModelField(field),
                allow_clear,
                Self::provider_model_config_field_choice_overlay_style(field),
            ));
            return;
        }
        let current = dialog
            .model_page
            .as_ref()
            .map(|page| provider_model_config_field_value(&page.draft, field))
            .unwrap_or_default();
        dialog.editor = Some(ProviderStudioEditor::new(
            ui_text::t(&self.i18n, "overlay-provider-studio-model-edit-title"),
            provider_model_config_field_prompt(&self.i18n, field),
            ui_text::t(&self.i18n, "overlay-provider-studio-edit-footer"),
            matches!(field, ProviderModelConfigField::Description),
            Editor::from_text(current),
            ProviderStudioEditorAction::ModelField(field),
        ));
    }

    pub(crate) fn activate_provider_studio_model_page_selection(
        &mut self,
        dialog: &mut ProviderStudioOverlay,
    ) {
        let Some(selected) = dialog
            .model_page
            .as_ref()
            .map(|page| page.selection.selected)
        else {
            return;
        };
        if selected == 0 {
            self.open_provider_studio_catalog_picker(dialog);
            return;
        }
        let Some(field) = provider_model_config_fields().get(selected - 1).copied() else {
            return;
        };
        self.activate_provider_studio_model_field_editor(dialog, field);
    }

    pub(crate) fn apply_provider_studio_catalog_selection(
        &mut self,
        dialog: &mut ProviderStudioOverlay,
        catalog: agena_api::resource::CatalogModelResource,
    ) -> UiResult<()> {
        let Some(page) = dialog.model_page.as_ref() else {
            return Err(crate::UiFailure::message(ui_text::t(
                &self.i18n,
                "flash-provider-studio-context-lost",
            )));
        };
        let model_id = page.draft.model_id.clone();
        let adapter_id = page.adapter_id.clone();
        let original_model_id = page.original_model_id.clone();
        let (_, current_value) = provider_model_config_draft_to_model_value(&page.draft)
            .map_err(crate::UiFailure::message)?;
        let value = agena_api::resource::model_catalog::apply_catalog_template_to_model_value(
            current_value,
            &catalog,
        )
        .map_err(crate::UiFailure::internal)?;
        let updated = provider_model_config_draft_from_value(model_id.as_str(), value)?;
        if let Some(page) = dialog.model_page.as_mut() {
            page.draft = updated;
            page.selected_catalog = Some(catalog.clone());
            page.catalog_selection_manual = true;
        }
        dialog.catalog_selections.insert(
            provider_studio_model_key(adapter_id.as_str(), original_model_id.as_str()),
            catalog,
        );
        Ok(())
    }

    pub(crate) fn commit_provider_studio_model_field(
        &mut self,
        dialog: &mut ProviderStudioOverlay,
        field: ProviderModelConfigField,
        value: String,
    ) -> UiResult<()> {
        let Some(page) = dialog.model_page.as_mut() else {
            return Err(crate::UiFailure::message(ui_text::t(
                &self.i18n,
                "flash-provider-studio-context-lost",
            )));
        };
        commit_provider_model_config_field(&mut page.draft, field, value)
            .map_err(crate::UiFailure::message)
    }

    pub(crate) fn save_provider_studio_model_page(&mut self, dialog: &mut ProviderStudioOverlay) {
        let Some(page) = dialog.model_page.as_ref() else {
            return;
        };
        let (model_id, model_value) = match provider_model_config_draft_to_model_value(&page.draft)
        {
            Ok(value) => value,
            Err(error) => {
                self.flash_error(error);
                return;
            }
        };
        let adapter_id = page.adapter_id.clone();
        let application = self.application.clone();
        let mut draft = crate::provider_studio_request_draft(dialog);
        for adapter in draft.adapters.values_mut() {
            adapter.user_agent_edit = None;
        }
        self.spawn_provider_studio_save(dialog, draft.provider_id.clone(), async move {
            application
                .save_provider_model_value(draft, &adapter_id, &model_id, model_value)
                .await
        });
    }

    pub(crate) fn delete_provider_studio_model(
        &mut self,
        dialog: &mut ProviderStudioOverlay,
        adapter_id: String,
        model_id: String,
    ) {
        if dialog.draft.source_provider_id.is_some() {
            self.request_provider_studio_delete_model(dialog, adapter_id, model_id);
        } else {
            remove_provider_studio_model_from_dialog(
                dialog,
                adapter_id.as_str(),
                model_id.as_str(),
            );
            dialog.selection.set_focus(ProviderStudioFocus::Models);
        }
    }

    pub(crate) fn delete_provider_studio_adapter(
        &mut self,
        dialog: &mut ProviderStudioOverlay,
        adapter_id: String,
    ) {
        if dialog.draft.source_provider_id.is_some()
            && dialog.configured_adapter_ids.contains(adapter_id.as_str())
        {
            self.request_provider_studio_delete_adapter(dialog, adapter_id);
        } else {
            remove_provider_studio_adapter_from_dialog(dialog, adapter_id.as_str());
            dialog.selection.set_focus(ProviderStudioFocus::Adapters);
        }
    }

    pub(crate) fn handle_provider_studio_model_page_key(
        &mut self,
        key: KeyEvent,
        dialog: &mut ProviderStudioOverlay,
    ) -> bool {
        let field_count = provider_model_config_fields().len() + 1;
        if dialog.model_page.is_none() {
            return false;
        }
        match resolve_tui_key(KeyContext::ProviderModel, key) {
            Some(KeyAction::Back) => {
                if let Some(page) = dialog.model_page.as_ref()
                    && page.catalog_selection_manual
                {
                    dialog.catalog_selections.remove(&provider_studio_model_key(
                        page.adapter_id.as_str(),
                        page.original_model_id.as_str(),
                    ));
                }
                dialog.model_page = None;
                false
            }
            Some(KeyAction::Activate) => {
                self.activate_provider_studio_model_page_selection(dialog);
                false
            }
            Some(KeyAction::Delete) if dialog.save_request.is_none() => {
                self.open_provider_studio_delete_selected_model_confirm(dialog);
                false
            }
            Some(KeyAction::ProviderSave) if dialog.save_request.is_none() => {
                self.save_provider_studio_model_page(dialog);
                false
            }
            _ if dialog.model_page.as_mut().is_some_and(|page| {
                page.selection
                    .handle_structural_navigation_key(key, field_count, 10)
            }) =>
            {
                false
            }
            _ => false,
        }
    }
}
use crate::{
    App, ChoiceOverlayAction, Editor, KeyEvent, ProviderAdapterModelsResource,
    ProviderModelConfigField, ProviderStudioEditor, ProviderStudioEditorAction,
    ProviderStudioFocus, ProviderStudioOverlay, UiResult, commit_provider_model_config_field,
    provider_model_config_draft_from_value, provider_model_config_draft_to_model_value,
    provider_model_config_field_editable, provider_model_config_field_prompt,
    provider_model_config_field_value, provider_model_config_fields, provider_studio_model_key,
    remove_provider_studio_adapter_from_dialog, remove_provider_studio_model_from_dialog, ui_text,
};
use agena_api::resource::ProviderModelResource;
use agena_tui::keymap::{KeyAction, KeyContext, resolve as resolve_tui_key};
