use crate::{
    App, ProviderStudioOverlay, provider_studio_candidate_adapter_ids,
    provider_studio_detail_fields, provider_studio_restore_model_selection,
    provider_studio_selected_adapter_models, provider_studio_visible_fields,
    retain_public_auth_config,
};

impl App {
    pub(crate) fn sync_provider_studio_shape(&self, dialog: &mut ProviderStudioOverlay) {
        if let Some(method) = dialog
            .auth_methods
            .iter()
            .find(|method| method.id == dialog.draft.auth.method)
        {
            retain_public_auth_config(&method.config_schema, &mut dialog.draft.auth.config);
        }
        dialog.adapter_candidate_ids = provider_studio_candidate_adapter_ids(dialog);
        let selectable = crate::provider_studio_request_adapter_ids(dialog);
        if !dialog.auth_methods.is_empty() {
            dialog.selected_adapter_ids = selectable.into_iter().collect();
        }
        dialog
            .selection
            .clamp_top(provider_studio_visible_fields(dialog).len());
        let detail_field_count = provider_studio_detail_fields(dialog).len();
        if let Some(detail_page) = dialog.detail_page.as_mut() {
            detail_page.selection.clamp(detail_field_count);
        }
        dialog
            .selection
            .clamp_left(dialog.adapter_candidate_ids.len());
        dialog.selection.clamp_right(
            provider_studio_selected_adapter_models(dialog)
                .map(|adapter| adapter.models.len())
                .unwrap_or_default(),
        );
        if !dialog.adapter_models.is_empty() {
            provider_studio_restore_model_selection(dialog);
        }
    }
}
