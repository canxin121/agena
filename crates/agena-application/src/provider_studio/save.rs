//! Provider Studio save/delete operations and configuration helpers.
//!
//! The operations are free functions over `&Application`; the public
//! `impl Application` surface delegates to this module.

use anyhow::{Context, anyhow};
use serde_json::{Map as JsonMap, Value as JsonValue, json};

use super::catalog::{
    apply_provider_auth_required_adapter_defaults_to_json_adapters,
    apply_provider_auth_required_adapter_defaults_to_json_value,
    build_provider_auth_patch_value_for_save, build_provider_patch_value_for_save,
    canonical_provider_model_id, catalog_lookup_candidates,
    catalog_model_to_provider_model_overlay, merge_provider_model_adapter_patch_for_save,
    preferred_catalog_model_for_lookup_ids, preferred_catalog_model_for_provider_model,
    provider_adapter_settings_path, provider_model_catalog_lookup_candidates,
    provider_model_json_for_model_id, provider_model_overlay_to_json,
    provider_model_selection_contains, provider_model_settings_path, provider_settings_path,
    quoted_settings_segment, required_provider_save_field, required_trimmed,
};
use crate::Application;
use crate::provider_queries::provider_adapter_models_response;
use agena_domain::ProviderId;
use agena_provider::draft::ProviderConfigDraft;
use agena_provider::draft::{
    ProviderStudioSaveError, ProviderStudioSaveField, ProviderStudioSaveResult,
};

// ---------------------------------------------------------------------------
// Config JSON helpers
// ---------------------------------------------------------------------------

/// Resolve a `plugins.list.<id>.settings.*` path into its plugin id and the
/// remaining config segments. Returns `None` when the path is not a plugin
/// config target.
pub(crate) fn plugin_settings_setting_target(
    path: &str,
) -> anyhow::Result<Option<(String, Vec<String>)>> {
    let segments = agena_domain::parse_json_path(path).map_err(anyhow::Error::new)?;
    if segments.len() < 4
        || segments.first().is_none_or(|segment| segment != "plugins")
        || segments.get(1).is_none_or(|segment| segment != "list")
        || segments.get(3).is_none_or(|segment| segment != "settings")
    {
        return Ok(None);
    }
    Ok(Some((segments[2].clone(), segments[4..].to_vec())))
}

pub(crate) fn default_static_plugin_record() -> JsonValue {
    json!({
        "enabled": true,
        "package": { "kind": "static" },
        "settings": null
    })
}

pub(crate) fn plugin_record_for_settings_edit(
    sources: &crate::dto::ConfigJsonSources,
    plugin_id: &str,
) -> JsonValue {
    let path = format!("plugins.list.{}", quoted_settings_segment(plugin_id));
    agena_domain::get_json_path(&sources.file, Some(path.as_str()))
        .ok()
        .filter(|value| value.is_object())
        .or_else(|| {
            agena_domain::get_json_path(&sources.effective, Some(path.as_str()))
                .ok()
                .filter(|value| value.is_object())
        })
        .unwrap_or_else(default_static_plugin_record)
}

pub(crate) fn normalize_plugin_record_for_settings_edit(
    record: &mut JsonValue,
) -> anyhow::Result<&mut JsonValue> {
    if !record.is_object() {
        *record = default_static_plugin_record();
    }
    let object = record
        .as_object_mut()
        .ok_or_else(|| anyhow!("plugin config record must be an object"))?;
    object
        .entry("enabled".to_owned())
        .or_insert(JsonValue::Bool(true));
    object
        .entry("package".to_owned())
        .or_insert_with(|| json!({ "kind": "static" }));
    Ok(object
        .entry("settings".to_owned())
        .or_insert_with(|| JsonValue::Object(JsonMap::new())))
}

pub(crate) fn set_nested_json_value(root: &mut JsonValue, segments: &[String], value: JsonValue) {
    if segments.is_empty() {
        *root = value;
        return;
    }
    if !root.is_object() {
        *root = JsonValue::Object(JsonMap::new());
    }
    let mut cursor = root;
    for segment in &segments[..segments.len().saturating_sub(1)] {
        let object = cursor.as_object_mut().expect("nested settings object");
        cursor = object
            .entry(segment.clone())
            .or_insert_with(|| JsonValue::Object(JsonMap::new()));
        if !cursor.is_object() {
            *cursor = JsonValue::Object(JsonMap::new());
        }
    }
    let object = cursor.as_object_mut().expect("nested settings object");
    object.insert(segments[segments.len() - 1].clone(), value);
}

pub(crate) fn remove_nested_json_value(root: &mut JsonValue, segments: &[String]) -> bool {
    if segments.is_empty() {
        let deleted = !root.is_null();
        *root = JsonValue::Null;
        return deleted;
    }
    let mut cursor = root;
    for segment in &segments[..segments.len().saturating_sub(1)] {
        let Some(next) = cursor
            .as_object_mut()
            .and_then(|object| object.get_mut(segment.as_str()))
        else {
            return false;
        };
        cursor = next;
    }
    cursor
        .as_object_mut()
        .and_then(|object| object.remove(segments[segments.len() - 1].as_str()))
        .is_some()
}

// ---------------------------------------------------------------------------
// Provider Studio operations
// ---------------------------------------------------------------------------

pub(crate) fn provider_config_draft(
    app: &Application,
    provider_id: Option<&str>,
) -> std::result::Result<ProviderConfigDraft, crate::ApplicationError> {
    let Some(provider_id) = provider_id.map(str::trim).filter(|value| !value.is_empty()) else {
        let mut draft = ProviderConfigDraft::new_empty();
        draft.normalize_shape();
        return Ok(draft);
    };

    let provider = app
        .provider_catalog()
        .configured_editor(&ProviderId::new(provider_id))
        .ok_or_else(|| {
            crate::ApplicationError::internal(format!("provider not found: {provider_id}"))
        })?;
    Ok(ProviderConfigDraft::from_configured_editor(provider))
}

pub(crate) fn configured_provider_adapter_ids(
    app: &Application,
    provider_id: Option<&str>,
) -> std::collections::BTreeSet<String> {
    let Some(provider_id) = provider_id.map(str::trim).filter(|value| !value.is_empty()) else {
        return std::collections::BTreeSet::new();
    };
    app.provider_catalog()
        .configured_routing(&ProviderId::new(provider_id))
        .map(|provider| {
            provider
                .adapters
                .into_iter()
                .map(|adapter| adapter.adapter_id)
                .collect()
        })
        .unwrap_or_default()
}

pub(crate) fn effective_provider_draft_adapter_ids(
    app: &Application,
    draft: &ProviderConfigDraft,
    extra_adapter_ids: &[String],
) -> std::collections::BTreeSet<String> {
    let mut adapter_ids = configured_provider_adapter_ids(app, draft.source_provider_id.as_deref());
    adapter_ids.extend(
        extra_adapter_ids
            .iter()
            .map(|value| value.trim())
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned),
    );
    adapter_ids
}

pub(crate) async fn list_draft_provider_adapter_models(
    app: &Application,
    draft: &ProviderConfigDraft,
    adapter_ids: &[String],
) -> std::result::Result<agena_api::resource::ProviderAdapterModelsResponse, crate::ApplicationError>
{
    let mut draft = draft.clone();
    draft.normalize_shape();
    let request = draft
        .build_listing_request(adapter_ids)
        .map_err(crate::ApplicationError::internal)?;
    let adapter_models = app
        .provider_catalog()
        .list_draft_adapter_models(request)
        .await
        .map_err(|error| crate::ApplicationError::internal_error(&error))?;
    Ok(provider_adapter_models_response(app, adapter_models))
}

pub(crate) async fn list_saved_provider_adapter_models(
    app: &Application,
    provider_id: &str,
    adapter_ids: &[String],
) -> std::result::Result<agena_api::resource::ProviderAdapterModelsResponse, crate::ApplicationError>
{
    let provider_id = provider_id.trim();
    let adapter_models = app
        .provider_catalog()
        .list_saved_adapter_models(&ProviderId::new(provider_id), adapter_ids.to_vec())
        .await
        .map_err(|error| crate::ApplicationError::internal_error(&error))?;
    Ok(provider_adapter_models_response(app, adapter_models))
}

pub(crate) async fn save_provider_draft(
    app: &Application,
    draft: ProviderConfigDraft,
    adapter_model_lists: &[agena_api::resource::ProviderAdapterModelsResource],
    selected_adapter_ids: &[String],
    selected_model_keys: &std::collections::BTreeSet<String>,
    model_config_values: &std::collections::BTreeMap<String, JsonValue>,
) -> std::result::Result<ProviderStudioSaveResult, ProviderStudioSaveError> {
    let mut draft = draft;
    draft.normalize_shape();
    let provider_id = required_provider_save_field(
        draft.provider_id.as_str(),
        ProviderStudioSaveField::ProviderId,
    )
    .map_err(ProviderStudioSaveError::Validation)?;
    if let Some(source_provider_id) = draft.source_provider_id.as_deref()
        && source_provider_id != provider_id
        && read_file_provider_settings_async(app, provider_id)
            .await
            .map_err(ProviderStudioSaveError::other)?
            .is_some()
    {
        return Err(ProviderStudioSaveError::other(anyhow!(
            "provider `{provider_id}` already exists; rename it to a different id"
        )));
    }
    let effective_adapter_ids = selected_adapter_ids
        .iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .collect::<std::collections::BTreeSet<_>>();
    draft
        .validate_for_adapters_for_save(&effective_adapter_ids)
        .map_err(ProviderStudioSaveError::Validation)?;

    let catalog_entries = app.lookup_model_catalog_models(
        &adapter_model_lists
            .iter()
            .flat_map(|adapter_models| {
                adapter_models
                    .models
                    .iter()
                    .flat_map(provider_model_catalog_lookup_candidates)
            })
            .collect::<Vec<_>>(),
    );
    let selected = selected_adapter_ids
        .iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .collect::<std::collections::BTreeSet<_>>();

    // Editing an existing provider under a new id is a rename: start from
    // the source provider's full file value so fields the draft does not
    // manage (such as `network`) are carried to the new key instead of
    // being dropped. For a plain save the source id equals the target id
    // and this reads the provider being edited.
    let existing_base_id = draft.source_provider_id.as_deref().unwrap_or(provider_id);
    let mut provider_value = read_file_provider_settings_async(app, existing_base_id)
        .await
        .map_err(ProviderStudioSaveError::other)?
        .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
    let provider_object = provider_value
        .as_object_mut()
        .ok_or(ProviderStudioSaveError::ExistingProviderSettingsMustBeObject)?;
    provider_object.remove("defaults");
    let mut adapters = provider_object
        .remove("adapters")
        .and_then(|value| value.as_object().cloned())
        .unwrap_or_default();
    let mut known_adapter_ids =
        configured_provider_adapter_ids(app, draft.source_provider_id.as_deref());
    known_adapter_ids.extend(effective_adapter_ids.iter().cloned());
    apply_provider_adapter_selection(&mut adapters, &known_adapter_ids, &selected)?;

    for adapter_models in adapter_model_lists {
        let adapter_id = adapter_models.adapter_id.as_str();
        if adapter_models.failure.is_some() || !selected.contains(adapter_id) {
            continue;
        }

        let mut adapter_value = adapters
            .remove(adapter_id)
            .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
        let adapter_object = adapter_value.as_object_mut().ok_or_else(|| {
            ProviderStudioSaveError::ProviderAdapterMustBeObject {
                adapter_id: adapter_id.to_owned(),
            }
        })?;
        let existing_models = adapter_object
            .get("models")
            .and_then(JsonValue::as_object)
            .cloned()
            .unwrap_or_default();
        let configured_models = adapter_models
            .models
            .iter()
            .filter(|model| {
                provider_model_selection_contains(
                    selected_model_keys,
                    adapter_id,
                    model.id.as_ref(),
                )
            })
            .map(|model| -> Result<_, ProviderStudioSaveError> {
                let generated =
                    generated_provider_model_settings(&catalog_entries, model.id.as_ref(), model)
                        .map_err(|error| {
                        ProviderStudioSaveError::other(
                            agena_failure::diagnostic::format_error_chain_with_context(
                                "failed to serialize generated provider model settings",
                                &error,
                            ),
                        )
                    })?;
                let configured = model_config_values
                    .get(&format!("{}\u{1f}{}", adapter_id, model.id))
                    .cloned()
                    .unwrap_or(generated);
                Ok((
                    model.id.to_string(),
                    if model_config_values
                        .contains_key(&format!("{}\u{1f}{}", adapter_id, model.id))
                    {
                        configured
                    } else {
                        preserve_existing_model_config(
                            configured,
                            existing_models.get(model.id.as_str()),
                        )
                    },
                ))
            })
            .collect::<Result<JsonMap<_, _>, _>>()?;
        adapter_object.insert("enabled".to_owned(), JsonValue::Bool(true));
        adapter_object.insert("models".to_owned(), JsonValue::Object(configured_models));
        adapters.insert(adapter_id.to_owned(), adapter_value);
    }

    apply_provider_auth_required_adapter_defaults_to_json_adapters(&draft, &mut adapters)?;

    provider_object.insert("enabled".to_owned(), JsonValue::Bool(true));
    provider_object.insert(
        "auth".to_owned(),
        JsonValue::Object(build_provider_auth_patch_value_for_save(&draft)?),
    );
    provider_object.insert("adapters".to_owned(), JsonValue::Object(adapters));
    set_provider_settings(app, provider_id, provider_value).await?;
    if let Some(source_provider_id) = draft.source_provider_id.as_deref()
        && source_provider_id != provider_id
    {
        // The provider was renamed; drop the previous key after writing the new
        // provider value. Provider-level model routing is not maintained
        // globally.
        let mut changes = JsonMap::new();
        changes.insert(source_provider_id.to_owned(), JsonValue::Null);
        patch_provider_settings_root(app, JsonValue::Object(changes)).await?;
    }
    Ok(ProviderStudioSaveResult::ProviderDraftSaved {
        provider_id: provider_id.to_owned(),
    })
}

pub(crate) async fn save_provider_adapter_matches(
    app: &Application,
    draft: ProviderConfigDraft,
    adapter_models: agena_api::resource::ProviderAdapterModelsResource,
) -> std::result::Result<ProviderStudioSaveResult, ProviderStudioSaveError> {
    let mut draft = draft;
    draft.normalize_shape();
    let provider_id = required_provider_save_field(
        draft.provider_id.as_str(),
        ProviderStudioSaveField::ProviderId,
    )
    .map_err(ProviderStudioSaveError::Validation)?;
    let adapter_id = required_provider_save_field(
        adapter_models.adapter_id.as_str(),
        ProviderStudioSaveField::AdapterId,
    )
    .map_err(ProviderStudioSaveError::Validation)?;
    let effective_adapter_ids =
        effective_provider_draft_adapter_ids(app, &draft, &[adapter_id.to_owned()]);
    draft
        .validate_for_adapters_for_save(&effective_adapter_ids)
        .map_err(ProviderStudioSaveError::Validation)?;
    let catalog_entries = app.lookup_model_catalog_models(
        &adapter_models
            .models
            .iter()
            .flat_map(provider_model_catalog_lookup_candidates)
            .collect::<Vec<_>>(),
    );
    let existing_models = read_file_provider_settings_async(app, provider_id)
        .await
        .map_err(ProviderStudioSaveError::other)?
        .as_ref()
        .and_then(JsonValue::as_object)
        .and_then(|provider| provider.get("adapters"))
        .and_then(JsonValue::as_object)
        .and_then(|adapters| adapters.get(adapter_id))
        .and_then(JsonValue::as_object)
        .and_then(|adapter| adapter.get("models"))
        .and_then(JsonValue::as_object)
        .cloned()
        .unwrap_or_default();
    let configured_models = adapter_models
        .models
        .iter()
        .map(|model| -> Result<_, ProviderStudioSaveError> {
            let model_id = canonical_provider_model_id(adapter_id, model.id.as_ref());
            let generated =
                generated_provider_model_settings(&catalog_entries, model_id.as_str(), model)
                    .map_err(|error| {
                        ProviderStudioSaveError::other(
                            agena_failure::diagnostic::format_error_chain_with_context(
                                "failed to serialize generated provider model settings",
                                &error,
                            ),
                        )
                    })?;
            Ok((
                model_id.clone(),
                preserve_existing_model_config(generated, existing_models.get(model_id.as_str())),
            ))
        })
        .collect::<Result<JsonMap<_, _>, _>>()?;
    let matched_model_count = adapter_models
        .models
        .iter()
        .filter(|model| {
            preferred_catalog_model_for_provider_model(&catalog_entries, model).is_some()
        })
        .count();
    let provider_patch =
        build_provider_adapter_matches_patch(&draft, adapter_id, configured_models)?;
    patch_provider_settings(app, provider_id, provider_patch).await?;
    Ok(ProviderStudioSaveResult::AdapterMatchesSaved {
        provider_id: provider_id.to_owned(),
        adapter_id: adapter_id.to_owned(),
        listed_model_count: adapter_models.models.len(),
        matched_model_count,
    })
}

#[derive(Debug, Clone)]
pub struct ProviderModelDraftDetails {
    pub value: JsonValue,
    pub catalog_defaults: Option<JsonValue>,
    pub catalog_model_id: Option<String>,
}

pub(crate) fn provider_model_draft_details(
    app: &Application,
    draft: &ProviderConfigDraft,
    adapter_id: &str,
    model_id: &str,
    provider_model: Option<&agena_api::resource::ProviderModelResource>,
) -> std::result::Result<ProviderModelDraftDetails, crate::ApplicationError> {
    let adapter_id =
        required_trimmed(adapter_id, "adapter_id").map_err(crate::ApplicationError::internal)?;
    let model_id =
        required_trimmed(model_id, "model_id").map_err(crate::ApplicationError::internal)?;
    let model_id = canonical_provider_model_id(adapter_id, model_id);
    let mut catalog_lookup_ids = [model_id.clone()]
        .into_iter()
        .chain(
            provider_model
                .map(provider_model_catalog_lookup_candidates)
                .into_iter()
                .flatten(),
        )
        .collect::<Vec<_>>();
    let configured = if let Some(provider_id) = draft.source_provider_id.as_deref() {
        let path = provider_model_settings_path(provider_id, adapter_id, model_id.as_str());
        let value = app
            .runtime_config_settings()
            .read_file_settings(agena_runtime::ConfigSettingsGetInput {
                target: agena_runtime::ConfigSettingsPathInput { path: Some(path) },
                source: agena_runtime::ConfigSettingsSource::File,
            })
            .map_err(|error| {
                crate::ApplicationError::internal(format!(
                    "failed to read configured provider model: {error}"
                ))
            })?
            .value;
        (!value.is_null()).then_some(value)
    } else {
        None
    };

    let pinned_catalog_id = configured
        .as_ref()
        .and_then(|value| value.get("catalog_model_id"))
        .and_then(JsonValue::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);
    if let Some(pinned) = pinned_catalog_id.as_ref() {
        catalog_lookup_ids.push(pinned.clone());
    }
    let catalog_entries = app.lookup_model_catalog_models(&catalog_lookup_ids);
    let matched_catalog = pinned_catalog_id
        .as_deref()
        .and_then(|pinned| {
            catalog_entries
                .iter()
                .find(|entry| entry.model_id == pinned)
        })
        .or_else(|| {
            preferred_catalog_model_for_lookup_ids(
                &catalog_entries,
                &catalog_lookup_candidates(model_id.as_str()),
            )
        })
        .or_else(|| {
            provider_model.and_then(|model| {
                preferred_catalog_model_for_provider_model(&catalog_entries, model)
            })
        });

    let provider_id_for_catalog = draft
        .source_provider_id
        .as_deref()
        .or_else(|| {
            let trimmed = draft.provider_id.trim();
            (!trimmed.is_empty()).then_some(trimmed)
        })
        .or_else(|| provider_model.map(|model| model.provider_id.as_str()));

    let catalog_defaults = matched_catalog
        .map(|entry| {
            provider_model_overlay_to_json(catalog_model_to_provider_model_overlay(
                entry,
                provider_id_for_catalog,
            ))
        })
        .transpose()
        .map_err(|error| {
            crate::ApplicationError::internal_error_with_context(
                "failed to serialize catalog model defaults",
                &error,
            )
        })?;
    let catalog_model_id = matched_catalog.map(|entry| entry.model_id.clone());

    let value = if let Some(configured) = configured {
        // Return the route's stored fields verbatim. The entry it names is the
        // base at read time, so copying the entry's values into `value` would
        // turn "follow this entry" into a frozen snapshot on the next save.
        configured
    } else if matched_catalog.is_some() {
        if let Some(provider_model) = provider_model {
            generated_provider_model_settings(&catalog_entries, model_id.as_str(), provider_model)
                .map_err(|error| {
                crate::ApplicationError::internal_error_with_context(
                    "failed to serialize generated provider model settings",
                    &error,
                )
            })?
        } else {
            JsonValue::Object(JsonMap::new())
        }
    } else {
        provider_model_json_for_model_id(&catalog_entries, model_id.as_str(), provider_model)
            .map_err(|error| {
                crate::ApplicationError::internal_error_with_context(
                    "failed to serialize provider model settings",
                    &error,
                )
            })?
    };

    Ok(ProviderModelDraftDetails {
        value,
        catalog_defaults,
        catalog_model_id,
    })
}

pub(crate) fn provider_model_draft_value(
    app: &Application,
    draft: &ProviderConfigDraft,
    adapter_id: &str,
    model_id: &str,
    provider_model: Option<&agena_api::resource::ProviderModelResource>,
) -> std::result::Result<JsonValue, crate::ApplicationError> {
    let adapter_id =
        required_trimmed(adapter_id, "adapter_id").map_err(crate::ApplicationError::internal)?;
    let model_id =
        required_trimmed(model_id, "model_id").map_err(crate::ApplicationError::internal)?;
    let model_id = canonical_provider_model_id(adapter_id, model_id);
    let catalog_lookup_ids = [model_id.clone()]
        .into_iter()
        .chain(
            provider_model
                .map(provider_model_catalog_lookup_candidates)
                .into_iter()
                .flatten(),
        )
        .collect::<Vec<_>>();
    let catalog_entries = app.lookup_model_catalog_models(&catalog_lookup_ids);
    if let Some(provider_id) = draft.source_provider_id.as_deref() {
        let path = provider_model_settings_path(provider_id, adapter_id, model_id.as_str());
        let configured = app
            .runtime_config_settings()
            .read_file_settings(agena_runtime::ConfigSettingsGetInput {
                target: agena_runtime::ConfigSettingsPathInput { path: Some(path) },
                source: agena_runtime::ConfigSettingsSource::File,
            })
            .map_err(|error| {
                crate::ApplicationError::internal(format!(
                    "failed to read configured provider model: {error}"
                ))
            })?
            .value;
        if !configured.is_null() {
            // Return the route's stored fields verbatim. The entry it names is
            // the base at read time, so copying the entry's values in here
            // would turn "follow this entry" into a frozen snapshot on the next
            // save. Unset fields deliberately stay unset and inherit.
            return Ok(configured);
        }
    }

    provider_model_json_for_model_id(&catalog_entries, model_id.as_str(), provider_model).map_err(
        |error| {
            crate::ApplicationError::internal_error_with_context(
                "failed to serialize provider model settings",
                &error,
            )
        },
    )
}

fn apply_provider_adapter_selection(
    adapters: &mut JsonMap<String, JsonValue>,
    known_adapter_ids: &std::collections::BTreeSet<String>,
    selected_adapter_ids: &std::collections::BTreeSet<&str>,
) -> std::result::Result<(), ProviderStudioSaveError> {
    for adapter_id in known_adapter_ids {
        adapters
            .entry(adapter_id.clone())
            .or_insert_with(|| json!({}));
    }
    for (adapter_id, adapter_value) in adapters {
        let adapter_object = adapter_value.as_object_mut().ok_or_else(|| {
            ProviderStudioSaveError::ProviderAdapterMustBeObject {
                adapter_id: adapter_id.clone(),
            }
        })?;
        adapter_object.insert(
            "enabled".to_owned(),
            JsonValue::Bool(selected_adapter_ids.contains(adapter_id.as_str())),
        );
    }
    Ok(())
}

/// Persist only the route for a catalog-backed model. Its metadata is resolved
/// from the refreshed catalog at runtime; copying catalog fields into config
/// would pin their current values and prevent future automatic updates.
fn generated_provider_model_settings(
    catalog_entries: &[crate::dto::CatalogModelResource],
    model_id: &str,
    provider_model: &agena_api::resource::ProviderModelResource,
) -> Result<JsonValue, serde_json::Error> {
    let matched = preferred_catalog_model_for_lookup_ids(
        catalog_entries,
        &catalog_lookup_candidates(model_id),
    )
    .or_else(|| preferred_catalog_model_for_provider_model(catalog_entries, provider_model));
    if let Some(catalog_model) = matched {
        let mut route = JsonMap::new();
        // Tool mode is operational policy, not catalog metadata. Preserve a
        // non-default policy while leaving model metadata dynamically resolved.
        let tools = catalog_model_to_provider_model_overlay(
            catalog_model,
            Some(&provider_model.provider_id),
        )
        .agena_tools;
        if !tools.is_default() {
            route.insert("agena_tools".to_owned(), serde_json::to_value(tools)?);
        }
        if !provider_model.native_compaction {
            route.insert("native_compaction".to_owned(), JsonValue::Bool(false));
        }
        return Ok(JsonValue::Object(route));
    }
    provider_model_json_for_model_id(catalog_entries, model_id, Some(provider_model))
}

/// Keep user-authored model overrides when a provider-level save refreshes the
/// route list. Re-saving a provider must not reset a model edited earlier in
/// the Model Studio (display name, limits, capabilities, modes, etc.).
fn preserve_existing_model_config(
    mut generated: JsonValue,
    existing: Option<&JsonValue>,
) -> JsonValue {
    let Some(existing_model) = existing.and_then(JsonValue::as_object) else {
        return generated;
    };
    let Some(generated_model) = generated.as_object_mut() else {
        return generated;
    };
    for (field, value) in existing_model {
        generated_model.insert(field.clone(), value.clone());
    }
    generated
}

fn build_provider_adapter_matches_patch(
    draft: &ProviderConfigDraft,
    adapter_id: &str,
    configured_models: JsonMap<String, JsonValue>,
) -> std::result::Result<JsonValue, ProviderStudioSaveError> {
    build_provider_patch_value_for_save(
        draft,
        json!({
            adapter_id: {
                "enabled": true,
                "models": configured_models,
            }
        }),
    )
}

// ---------------------------------------------------------------------------
// settings.rs operations
// ---------------------------------------------------------------------------

pub(crate) fn read_file_provider_settings(
    app: &Application,
    provider_id: &str,
) -> anyhow::Result<Option<JsonValue>> {
    let configured = app
        .runtime_config_settings()
        .read_file_settings(agena_runtime::ConfigSettingsGetInput {
            target: agena_runtime::ConfigSettingsPathInput {
                path: Some(provider_settings_path(provider_id)),
            },
            source: agena_runtime::ConfigSettingsSource::File,
        })
        // RuntimeConfigSettingsError intentionally displays only its safe
        // presentation. This is an internal diagnostic boundary, so retain
        // the operator diagnostic before attaching our operation context.
        .map_err(|error| anyhow!(error.diagnostic().to_owned()))
        .context("failed to read configured provider")?
        .value;
    if configured.is_null() {
        Ok(None)
    } else {
        Ok(Some(configured))
    }
}

async fn read_file_provider_settings_async(
    app: &Application,
    provider_id: &str,
) -> anyhow::Result<Option<JsonValue>> {
    let provider_id = provider_id.to_owned();
    app.run_blocking(move |app| read_file_provider_settings(app, &provider_id))
        .await?
}

pub(crate) async fn save_provider_model_value(
    app: &Application,
    draft: ProviderConfigDraft,
    adapter_id: &str,
    model_id: &str,
    model_value: JsonValue,
) -> std::result::Result<ProviderStudioSaveResult, ProviderStudioSaveError> {
    let mut draft = draft;
    draft.normalize_shape();
    let provider_id = required_provider_save_field(
        draft.provider_id.as_str(),
        ProviderStudioSaveField::ProviderId,
    )
    .map_err(ProviderStudioSaveError::Validation)?;
    let adapter_id = required_provider_save_field(adapter_id, ProviderStudioSaveField::AdapterId)
        .map_err(ProviderStudioSaveError::Validation)?;
    let model_id = required_provider_save_field(model_id, ProviderStudioSaveField::ModelId)
        .map_err(ProviderStudioSaveError::Validation)?;
    let model_id = canonical_provider_model_id(adapter_id, model_id);
    let JsonValue::Object(_) = &model_value else {
        return Err(ProviderStudioSaveError::ProviderModelConfigMustBeObject);
    };
    let effective_adapter_ids =
        effective_provider_draft_adapter_ids(app, &draft, &[adapter_id.to_owned()]);
    draft
        .validate_for_adapters_for_save(&effective_adapter_ids)
        .map_err(ProviderStudioSaveError::Validation)?;
    let path = provider_adapter_settings_path(
        draft.source_provider_id.as_deref().unwrap_or(provider_id),
        adapter_id,
    );
    let existing_adapter = Some(
        app.run_blocking(move |app| {
            app.runtime_config_settings()
                .read_file_settings(agena_runtime::ConfigSettingsGetInput {
                    target: agena_runtime::ConfigSettingsPathInput { path: Some(path) },
                    source: agena_runtime::ConfigSettingsSource::File,
                })
                .map(|response| response.value)
        })
        .await
        .map_err(ProviderStudioSaveError::other)?
        .map_err(ProviderStudioSaveError::other)?,
    );
    let model_overlay =
        serde_json::from_value::<agena_provider::ResolvedProviderModelConfig>(model_value)
            .map_err(ProviderStudioSaveError::other)?;
    let mut model_patch = provider_model_overlay_to_json(model_overlay).map_err(|error| {
        ProviderStudioSaveError::other(agena_failure::diagnostic::format_error_chain_with_context(
            "failed to serialize provider model settings before saving them",
            &error,
        ))
    })?;
    // Settings patches merge recursively, so an omitted field keeps its stored
    // value. The editor sends only the fields the route actually carries, so
    // every definition field it left out must be written as null: otherwise
    // "follow this catalog entry" would silently keep the values a previous
    // edit froze on the route.
    if let JsonValue::Object(model) = &mut model_patch {
        model
            .entry("catalog_model_id".to_owned())
            .or_insert(JsonValue::Null);
        match model.get_mut("compaction") {
            Some(JsonValue::Object(compaction)) => {
                for key in [
                    "auto",
                    "threshold_percent",
                    "threshold_tokens",
                    "reserved_tokens",
                ] {
                    compaction.entry(key.to_owned()).or_insert(JsonValue::Null);
                }
            }
            None => {
                model.insert("compaction".to_owned(), JsonValue::Null);
            }
            _ => {}
        }
        for field in agena_api::resource::model_catalog::ROUTE_DEFINITION_FIELDS {
            model.entry((*field).to_owned()).or_insert(JsonValue::Null);
        }
    }
    let mut adapter_patch = merge_provider_model_adapter_patch_for_save(
        existing_adapter,
        adapter_id,
        model_id.as_str(),
        model_patch,
    )?;
    apply_provider_auth_required_adapter_defaults_to_json_value(
        &draft,
        adapter_id,
        &mut adapter_patch,
    )?;
    let mut provider_patch = JsonMap::new();
    provider_patch.insert("enabled".to_owned(), JsonValue::Bool(true));
    provider_patch.insert(
        "auth".to_owned(),
        JsonValue::Object(build_provider_auth_patch_value_for_save(&draft)?),
    );
    provider_patch.insert(
        "adapters".to_owned(),
        json!({
            adapter_id: adapter_patch,
        }),
    );
    patch_provider_settings(app, provider_id, JsonValue::Object(provider_patch)).await?;
    Ok(ProviderStudioSaveResult::ConfiguredModelSaved {
        provider_id: provider_id.to_owned(),
        adapter_id: adapter_id.to_owned(),
        model_id,
    })
}

pub(crate) async fn delete_provider_model(
    app: &Application,
    draft: ProviderConfigDraft,
    adapter_id: &str,
    model_id: &str,
) -> std::result::Result<ProviderStudioSaveResult, ProviderStudioSaveError> {
    let mut draft = draft;
    draft.normalize_shape();
    let provider_id = required_provider_save_field(
        draft.provider_id.as_str(),
        ProviderStudioSaveField::ProviderId,
    )
    .map_err(ProviderStudioSaveError::Validation)?;
    let adapter_id = required_provider_save_field(adapter_id, ProviderStudioSaveField::AdapterId)
        .map_err(ProviderStudioSaveError::Validation)?;
    let model_id = required_provider_save_field(model_id, ProviderStudioSaveField::ModelId)
        .map_err(ProviderStudioSaveError::Validation)?;
    let model_id = canonical_provider_model_id(adapter_id, model_id);
    let _ = draft;

    let mut provider_value = read_file_provider_settings_async(app, provider_id)
        .await
        .map_err(ProviderStudioSaveError::other)?
        .ok_or(ProviderStudioSaveError::ExistingProviderSettingsMustBeObject)?;
    let provider_object = provider_value
        .as_object_mut()
        .ok_or(ProviderStudioSaveError::ExistingProviderSettingsMustBeObject)?;
    let adapters = provider_object
        .get_mut("adapters")
        .and_then(JsonValue::as_object_mut)
        .ok_or(ProviderStudioSaveError::ConfiguredProviderAdapterSettingsMustBeObject)?;
    let adapter = adapters
        .get_mut(adapter_id)
        .and_then(JsonValue::as_object_mut)
        .ok_or_else(|| ProviderStudioSaveError::ProviderAdapterMustBeObject {
            adapter_id: adapter_id.to_owned(),
        })?;
    let models = adapter
        .get_mut("models")
        .and_then(JsonValue::as_object_mut)
        .ok_or(ProviderStudioSaveError::ConfiguredProviderAdapterModelsMustBeObject)?;
    models.remove(model_id.as_str());

    set_provider_settings(app, provider_id, provider_value).await?;
    Ok(ProviderStudioSaveResult::ModelDeleted {
        provider_id: provider_id.to_owned(),
        adapter_id: adapter_id.to_owned(),
        model_id,
    })
}

pub(crate) async fn delete_provider(
    app: &Application,
    provider_id: &str,
) -> std::result::Result<ProviderStudioSaveResult, ProviderStudioSaveError> {
    let provider_id =
        required_provider_save_field(provider_id, ProviderStudioSaveField::ProviderId)
            .map_err(ProviderStudioSaveError::Validation)?;
    let provider_value = read_file_provider_settings_async(app, provider_id)
        .await
        .map_err(ProviderStudioSaveError::other)?
        .ok_or(ProviderStudioSaveError::ExistingProviderSettingsMustBeObject)?;
    if !provider_value.is_object() {
        return Err(ProviderStudioSaveError::ExistingProviderSettingsMustBeObject);
    }

    let mut changes = JsonMap::new();
    changes.insert(provider_id.to_owned(), JsonValue::Null);
    patch_provider_settings_root(app, JsonValue::Object(changes)).await?;
    Ok(ProviderStudioSaveResult::ProviderDeleted {
        provider_id: provider_id.to_owned(),
    })
}

pub(crate) async fn delete_provider_adapter(
    app: &Application,
    draft: ProviderConfigDraft,
    adapter_id: &str,
) -> std::result::Result<ProviderStudioSaveResult, ProviderStudioSaveError> {
    let mut draft = draft;
    draft.normalize_shape();
    let provider_id = required_provider_save_field(
        draft.provider_id.as_str(),
        ProviderStudioSaveField::ProviderId,
    )
    .map_err(ProviderStudioSaveError::Validation)?;
    let adapter_id = required_provider_save_field(adapter_id, ProviderStudioSaveField::AdapterId)
        .map_err(ProviderStudioSaveError::Validation)?;

    let mut provider_value = read_file_provider_settings_async(app, provider_id)
        .await
        .map_err(ProviderStudioSaveError::other)?
        .ok_or(ProviderStudioSaveError::ExistingProviderSettingsMustBeObject)?;
    let provider_object = provider_value
        .as_object_mut()
        .ok_or(ProviderStudioSaveError::ExistingProviderSettingsMustBeObject)?;
    let (removed_model_count, delete_provider_after) = {
        let adapters = provider_object
            .get_mut("adapters")
            .and_then(JsonValue::as_object_mut)
            .ok_or(ProviderStudioSaveError::ConfiguredProviderAdapterSettingsMustBeObject)?;
        let removed_adapter_value = adapters.remove(adapter_id).ok_or_else(|| {
            ProviderStudioSaveError::ProviderAdapterMustBeObject {
                adapter_id: adapter_id.to_owned(),
            }
        })?;
        let removed_adapter = removed_adapter_value.as_object().ok_or_else(|| {
            ProviderStudioSaveError::ProviderAdapterMustBeObject {
                adapter_id: adapter_id.to_owned(),
            }
        })?;
        let removed_model_count = match removed_adapter.get("models") {
            Some(JsonValue::Object(models)) => models.len(),
            Some(JsonValue::Null) | None => 0,
            Some(_) => {
                return Err(ProviderStudioSaveError::ConfiguredProviderAdapterModelsMustBeObject);
            }
        };
        (removed_model_count, adapters.is_empty())
    };
    if delete_provider_after {
        return delete_provider(app, provider_id).await;
    }

    set_provider_settings(app, provider_id, provider_value).await?;
    Ok(ProviderStudioSaveResult::AdapterDeleted {
        provider_id: provider_id.to_owned(),
        adapter_id: adapter_id.to_owned(),
        removed_model_count,
    })
}

pub(crate) async fn patch_provider_settings(
    app: &Application,
    provider_id: &str,
    provider_patch: JsonValue,
) -> std::result::Result<agena_runtime::ConfigSettingsEditResponse, ProviderStudioSaveError> {
    let provider_id = provider_id.to_owned();
    let response = app
        .run_blocking(move |app| {
            app.runtime_config_settings().patch_file_settings(
                agena_runtime::ConfigSettingsPatchInput {
                    target: agena_runtime::ConfigSettingsPathInput {
                        path: Some("providers".to_owned()),
                    },
                    changes: json!({
                        provider_id: provider_patch,
                    }),
                    options: agena_runtime::ConfigSettingsEditOptions {
                        expected_revision: None,
                        dry_run: false,
                        validate: true,
                        reload: true,
                    },
                },
            )
        })
        .await
        .map_err(ProviderStudioSaveError::other)?
        .map_err(provider_studio_save_error_from_settings)?;

    if response.reload_required {
        app.runtime_control()
            .reload()
            .await
            .context("failed to reload runtime after provider settings change")
            .map_err(provider_studio_save_error_from_anyhow)?;
    }
    Ok(response)
}

/// Patch the `providers` root map atomically. Null values delete provider keys
/// before the resulting document is validated.
pub(crate) async fn patch_provider_settings_root(
    app: &Application,
    changes: JsonValue,
) -> std::result::Result<agena_runtime::ConfigSettingsEditResponse, ProviderStudioSaveError> {
    let response = app
        .run_blocking(move |app| {
            app.runtime_config_settings().patch_file_settings(
                agena_runtime::ConfigSettingsPatchInput {
                    target: agena_runtime::ConfigSettingsPathInput {
                        path: Some("providers".to_owned()),
                    },
                    changes,
                    options: agena_runtime::ConfigSettingsEditOptions {
                        expected_revision: None,
                        dry_run: false,
                        validate: true,
                        reload: true,
                    },
                },
            )
        })
        .await
        .map_err(ProviderStudioSaveError::other)?
        .map_err(provider_studio_save_error_from_settings)?;

    if response.reload_required {
        app.runtime_control()
            .reload()
            .await
            .context("failed to reload runtime after provider settings change")
            .map_err(provider_studio_save_error_from_anyhow)?;
    }
    Ok(response)
}

pub(crate) async fn set_provider_settings(
    app: &Application,
    provider_id: &str,
    provider_value: JsonValue,
) -> std::result::Result<agena_runtime::ConfigSettingsEditResponse, ProviderStudioSaveError> {
    let provider_id = provider_id.to_owned();
    let response = app
        .run_blocking(move |app| {
            app.runtime_config_settings()
                .set_file_setting(agena_runtime::ConfigSettingsSetInput {
                    path: format!("providers.{}", quoted_settings_segment(&provider_id)),
                    value: provider_value,
                    options: agena_runtime::ConfigSettingsEditOptions {
                        expected_revision: None,
                        dry_run: false,
                        validate: true,
                        reload: true,
                    },
                })
        })
        .await
        .map_err(ProviderStudioSaveError::other)?
        .map_err(provider_studio_save_error_from_settings)?;

    if response.reload_required {
        app.runtime_control()
            .reload()
            .await
            .context("failed to reload runtime after provider settings change")
            .map_err(provider_studio_save_error_from_anyhow)?;
    }
    Ok(response)
}

/// Picks the effective thinking-mode selector for the composer status: the
/// mode the model marks as default, or the first listed mode when no default
/// is marked (catalog models commonly leave every mode unmarked). Returns
/// `None` only when the model exposes no thinking modes at all.
pub(crate) fn default_thinking_mode_selector(
    modes: &[agena_domain::ModelThinkingMode],
) -> Option<String> {
    modes
        .iter()
        .find(|mode| mode.is_default)
        .or_else(|| modes.first())
        .and_then(|mode| mode.selector().map(|selector| selector.into_owned()))
}

/// Picks the effective speed-mode name for the composer status. A speed mode
/// is only effective by default when the model explicitly marks it as such;
/// an unmarked speed catalog means that no speed override should be sent and
/// the provider/model native default should be used.
pub(crate) fn default_speed_mode_name(
    modes: &std::collections::BTreeMap<String, agena_domain::ModelSpeedMode>,
) -> Option<String> {
    modes
        .iter()
        .find(|(_, mode)| mode.is_default)
        .map(|(name, _)| name.clone())
}

/// Preserve every `anyhow` context/source layer before projecting the
/// diagnostic into the user-safe Provider Studio failure channel.
pub(crate) fn provider_studio_save_error_from_anyhow(
    error: anyhow::Error,
) -> ProviderStudioSaveError {
    let diagnostic = agena_failure::diagnostic::format_error_chain(error.as_ref());
    if matches!(
        error.downcast_ref::<agena_runtime::RuntimeControlServiceError>(),
        Some(agena_runtime::RuntimeControlServiceError::Shutdown)
    ) {
        return ProviderStudioSaveError::Other(
            crate::ApplicationError::service_unavailable(diagnostic)
                .failure
                .as_ref()
                .into(),
        );
    }
    ProviderStudioSaveError::other(diagnostic)
}

fn provider_studio_save_error_from_settings(
    error: agena_runtime::RuntimeConfigSettingsError,
) -> ProviderStudioSaveError {
    tracing::error!(
        failure_id = %error.failure().id,
        failure_code = %error.failure().code,
        diagnostic = error.diagnostic(),
        "Provider Studio settings update failed"
    );
    ProviderStudioSaveError::Other(error.failure().into())
}
