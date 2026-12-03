pub(crate) fn provider_studio_candidate_adapter_ids(dialog: &ProviderStudioOverlay) -> Vec<String> {
    let mut ids = provider_studio_auth_method(dialog)
        .map(agena_tui_provider_studio::compatible_adapters)
        .unwrap_or_default();
    // Saved routes remain visible for inspection and deletion, even when their
    // auth method is missing or the selected method cannot use them.
    for id in &dialog.configured_adapter_ids {
        if !ids.contains(id) {
            ids.push(id.clone());
        }
    }
    ids
}

pub(crate) fn provider_studio_adapter_selectable(
    dialog: &ProviderStudioOverlay,
    adapter_id: &str,
) -> bool {
    provider_studio_auth_method(dialog).is_some_and(|method| method.supports_protocol(adapter_id))
}

pub(crate) fn provider_studio_custom_user_agent<'a>(
    draft: &'a ProviderConfigDraft,
    adapter_id: &str,
) -> Option<&'a str> {
    let adapter = draft.adapters.get(adapter_id)?;
    match &adapter.user_agent_edit {
        Some(edit) => edit.user_agent(),
        None => adapter
            .configured_user_agent
            .as_ref()?
            .user_agent
            .as_deref(),
    }
}

pub(crate) fn provider_studio_request_draft(dialog: &ProviderStudioOverlay) -> ProviderConfigDraft {
    let mut draft = dialog.draft.clone();
    if let Some(method) = provider_studio_auth_method(dialog) {
        draft.adapters.retain(|id, _| method.supports_protocol(id));
    }
    draft
}

pub(crate) fn provider_studio_request_adapter_ids(dialog: &ProviderStudioOverlay) -> Vec<String> {
    dialog
        .selected_adapter_ids
        .iter()
        .filter(|adapter_id| provider_studio_adapter_selectable(dialog, adapter_id))
        .cloned()
        .collect()
}

pub(crate) fn restore_provider_studio_adapter_selection(
    dialog: &mut ProviderStudioOverlay,
    selected_adapter_ids: &BTreeSet<String>,
    selected_adapter_id: Option<&str>,
) {
    dialog.selected_adapter_ids = selected_adapter_ids
        .iter()
        .filter(|adapter_id| provider_studio_adapter_selectable(dialog, adapter_id))
        .cloned()
        .collect();
    if let Some(adapter_id) = selected_adapter_id
        && let Some(index) = dialog
            .adapter_candidate_ids
            .iter()
            .position(|candidate| candidate == adapter_id)
    {
        dialog.selection.set_left_selected(index);
    }
}

pub(crate) fn provider_studio_selected_adapter_id(
    dialog: &ProviderStudioOverlay,
) -> Option<String> {
    dialog
        .adapter_candidate_ids
        .get(dialog.selection.left_selected())
        .cloned()
}

pub(crate) fn provider_studio_selected_adapter_models(
    dialog: &ProviderStudioOverlay,
) -> Option<&ProviderAdapterModelsResource> {
    let adapter_id = dialog
        .adapter_candidate_ids
        .get(dialog.selection.left_selected())?;
    dialog
        .adapter_models
        .iter()
        .find(|adapter_models| adapter_models.adapter_id == *adapter_id)
}

pub(crate) fn provider_studio_selected_model_target(
    dialog: &ProviderStudioOverlay,
) -> Option<(String, String, Option<ProviderModelResource>)> {
    let adapter_models = provider_studio_selected_adapter_models(dialog)?;
    let model = adapter_models
        .models
        .get(dialog.selection.right_selected())?
        .clone();
    Some((
        adapter_models.adapter_id.clone(),
        model.id.to_string(),
        Some(model),
    ))
}

pub(crate) fn provider_studio_selected_adapter_models_for_save(
    dialog: &ProviderStudioOverlay,
) -> Option<ProviderAdapterModelsResource> {
    let adapter_id = provider_studio_selected_adapter_id(dialog)?;
    if !provider_studio_adapter_selectable(dialog, &adapter_id) {
        return None;
    }
    let Some(adapter_models) = provider_studio_selected_adapter_models(dialog) else {
        // A new route with a User-Agent edit can be saved before model discovery.
        return (!dialog.configured_adapter_ids.contains(&adapter_id)
            && dialog
                .draft
                .adapters
                .get(&adapter_id)
                .is_some_and(|adapter| adapter.user_agent_edit.is_some()))
        .then_some(ProviderAdapterModelsResource {
            adapter_id,
            enabled: true,
            resolved_base_url: None,
            models: Vec::new(),
            failure: None,
        });
    };
    let ProviderAdapterModelsResource {
        adapter_id,
        enabled,
        resolved_base_url,
        models,
        failure,
    } = adapter_models;
    let selected_models = models
        .iter()
        .filter(|model| {
            provider_studio_model_selected(dialog, adapter_id.as_str(), model.id.as_ref())
        })
        .cloned()
        .collect::<Vec<_>>();
    Some(ProviderAdapterModelsResource {
        adapter_id: adapter_id.clone(),
        enabled: *enabled,
        resolved_base_url: resolved_base_url.clone(),
        models: selected_models,
        failure: failure.clone(),
    })
}

pub(crate) fn provider_studio_model_selected(
    dialog: &ProviderStudioOverlay,
    adapter_id: &str,
    model_id: &str,
) -> bool {
    dialog
        .selected_model_keys
        .contains(provider_studio_model_key(adapter_id, model_id).as_str())
}

pub(crate) fn provider_studio_available_model_keys(
    adapter_models: &[ProviderAdapterModelsResource],
) -> BTreeSet<String> {
    adapter_models
        .iter()
        .flat_map(|adapter_models| {
            adapter_models.models.iter().map(|model| {
                provider_studio_model_key(adapter_models.adapter_id.as_str(), model.id.as_ref())
            })
        })
        .collect()
}

pub(crate) fn provider_studio_new_selected_model_keys(
    adapter_models: &[ProviderAdapterModelsResource],
    selected_adapter_ids: &BTreeSet<String>,
    previously_available: &BTreeSet<String>,
) -> BTreeSet<String> {
    adapter_models
        .iter()
        .filter(|adapter_models| {
            adapter_models.failure.is_none()
                && selected_adapter_ids.contains(adapter_models.adapter_id.as_str())
        })
        .flat_map(|adapter_models| {
            adapter_models.models.iter().filter_map(|model| {
                let key = provider_studio_model_key(
                    adapter_models.adapter_id.as_str(),
                    model.id.as_ref(),
                );
                (!previously_available.contains(key.as_str())).then_some(key)
            })
        })
        .collect()
}

pub(crate) fn provider_studio_merge_refreshed_adapter_models(
    existing: Vec<ProviderAdapterModelsResource>,
    refreshed: Vec<ProviderAdapterModelsResource>,
    selected_adapter_ids: &BTreeSet<String>,
) -> Vec<ProviderAdapterModelsResource> {
    let mut by_adapter = existing
        .into_iter()
        .map(|adapter| (adapter.adapter_id.clone(), adapter))
        .collect::<std::collections::BTreeMap<_, _>>();
    for adapter in refreshed {
        if selected_adapter_ids.contains(adapter.adapter_id.as_str()) {
            by_adapter.insert(adapter.adapter_id.clone(), adapter);
        }
    }
    by_adapter.into_values().collect()
}

pub(crate) fn provider_studio_restore_model_selection(dialog: &mut ProviderStudioOverlay) {
    let available = provider_studio_available_model_keys(&dialog.adapter_models);
    dialog
        .selected_model_keys
        .retain(|model_key| available.contains(model_key));
    for adapter_models in &dialog.adapter_models {
        let adapter_selected = dialog
            .selected_adapter_ids
            .contains(adapter_models.adapter_id.as_str());
        if !adapter_selected || adapter_models.failure.is_some() {
            continue;
        }
        let has_any = adapter_models.models.iter().any(|model| {
            provider_studio_model_selected(
                dialog,
                adapter_models.adapter_id.as_str(),
                model.id.as_ref(),
            )
        });
        if !has_any {
            for model in &adapter_models.models {
                dialog.selected_model_keys.insert(provider_studio_model_key(
                    adapter_models.adapter_id.as_str(),
                    model.id.as_ref(),
                ));
            }
        }
    }
}

use crate::{
    BTreeSet, ProviderAdapterModelsResource, ProviderConfigDraft, ProviderModelResource,
    ProviderStudioOverlay, provider_studio_auth_method, provider_studio_model_key,
};
