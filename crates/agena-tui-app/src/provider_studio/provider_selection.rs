pub(crate) fn provider_studio_request_key(
    draft: &ProviderConfigDraft,
    adapter_ids: &[String],
) -> String {
    draft.request_fingerprint(adapter_ids)
}

pub(crate) fn provider_studio_auth_request_key(
    draft: &ProviderConfigDraft,
    action: &str,
) -> String {
    format!("{action}:{}", provider_studio_request_key(draft, &[]))
}

pub(crate) fn provider_studio_candidate_adapter_ids(
    draft: &ProviderConfigDraft,
    configured_adapter_ids: BTreeSet<String>,
) -> Vec<String> {
    let mut adapter_ids = draft
        .auth_kind
        .adapter_rules()
        .iter()
        .map(|rule| rule.adapter_id.to_owned())
        .collect::<Vec<_>>();
    let mut configured_extras = configured_adapter_ids.into_iter().collect::<Vec<_>>();
    configured_extras.sort();
    for adapter_id in configured_extras {
        if !adapter_ids.iter().any(|candidate| candidate == &adapter_id) {
            adapter_ids.push(adapter_id);
        }
    }
    adapter_ids
}

pub(crate) fn provider_studio_effective_adapter_ids(
    dialog: &ProviderStudioOverlay,
) -> BTreeSet<String> {
    dialog.selected_adapter_ids.clone()
}

pub(crate) fn provider_studio_adapter_selectable(
    dialog: &ProviderStudioOverlay,
    adapter_id: &str,
) -> bool {
    provider_studio_adapter_rule(dialog, adapter_id).is_some()
}

pub(crate) fn provider_studio_adapter_identity_profiles<'a>(
    draft: &'a ProviderConfigDraft,
    adapter_id: &str,
) -> &'a [ProviderClientIdentityProfile] {
    let profiles = supported_client_identities_for_adapter(
        adapter_id,
        draft.auth_kind.credential_issuer(),
        None,
        None,
    );
    // The configured projection knows the saved backend and capability family.
    // A draft credential issuer can also determine the profile for its route.
    if profiles == supported_client_identities_for_adapter(adapter_id, None, None, None)
        && let Some(configured) = draft.configured_adapter_identities.get(adapter_id)
        && !configured.supported_client_identities.is_empty()
    {
        return &configured.supported_client_identities;
    }
    profiles
}

pub(crate) fn provider_studio_request_adapter_ids(dialog: &ProviderStudioOverlay) -> Vec<String> {
    dialog
        .selected_adapter_ids
        .iter()
        .filter(|adapter_id| provider_studio_adapter_selectable(dialog, adapter_id.as_str()))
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
        .filter(|adapter_id| {
            dialog
                .adapter_candidate_ids
                .iter()
                .any(|candidate| candidate == *adapter_id)
                && provider_studio_adapter_selectable(dialog, adapter_id.as_str())
        })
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

pub(crate) fn provider_studio_adapter_rule(
    dialog: &ProviderStudioOverlay,
    adapter_id: &str,
) -> Option<&'static ProviderDraftAdapterRule> {
    dialog.draft.auth_kind.adapter_rule(adapter_id)
}

pub(crate) fn provider_studio_base_url_visible(dialog: &ProviderStudioOverlay) -> bool {
    if !dialog.draft.auth.base_url.trim().is_empty() {
        return true;
    }
    match dialog.draft.auth_kind {
        ProviderDraftAuthKind::Unset => false,
        ProviderDraftAuthKind::ApiPending => false,
        ProviderDraftAuthKind::Api => {
            let effective = provider_studio_effective_adapter_ids(dialog);
            if effective.is_empty() {
                dialog
                    .draft
                    .auth_kind
                    .adapter_rules()
                    .iter()
                    .any(|rule| rule.requires_base_url)
            } else {
                effective
                    .iter()
                    .filter_map(|adapter_id| {
                        provider_studio_adapter_rule(dialog, adapter_id.as_str())
                    })
                    .any(|rule| rule.requires_base_url)
            }
        }
        ProviderDraftAuthKind::ClineApi => false,
        ProviderDraftAuthKind::Gitlab => false,
        ProviderDraftAuthKind::Credential(Some(issuer)) => issuer.uses_http_endpoint(),
        ProviderDraftAuthKind::Credential(None) => false,
        ProviderDraftAuthKind::BedrockSigv4 => true,
        ProviderDraftAuthKind::None => false,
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
    let Some(adapter_models) = provider_studio_selected_adapter_models(dialog) else {
        let adapter_id = provider_studio_selected_adapter_id(dialog)?;
        // A new route with an identity edit can be saved before model discovery.
        return (!dialog.configured_adapter_ids.contains(&adapter_id)
            && dialog.draft.adapter_identities.contains_key(&adapter_id)
            && provider_studio_adapter_selectable(dialog, &adapter_id))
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

pub(crate) fn provider_studio_supports_saved_model_listing(draft: &ProviderConfigDraft) -> bool {
    draft.supports_saved_model_listing()
}

pub(crate) fn provider_studio_can_request_adapter_models(dialog: &ProviderStudioOverlay) -> bool {
    if dialog.draft.auth_kind.supports_draft_model_listing() {
        return true;
    }
    dialog.draft.source_provider_id.is_some()
        && provider_studio_supports_saved_model_listing(&dialog.draft)
}

pub(crate) fn provider_studio_summary_value(value: &str, max_width: usize) -> Option<String> {
    let value = value.trim();
    (!value.is_empty()).then(|| truncate_display_width(value, max_width))
}

pub(crate) enum ProviderStudioAuthStatus {
    Pending,
    Unset,
    None,
    SelectSubtype,
    SelectIssuer,
    Configured,
    Partial,
}
use super::{
    BTreeSet, ProviderAdapterModelsResource, ProviderConfigDraft, ProviderDraftAdapterRule,
    ProviderDraftAuthKind, ProviderStudioOverlay, provider_studio_model_key,
    truncate_display_width,
};
use agena_api::resource::ProviderModelResource;
use agena_provider::{ProviderClientIdentityProfile, supported_client_identities_for_adapter};
