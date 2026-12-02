//! Provider Studio save/delete operations and configuration helpers.
//!
//! The operations are free functions over `&Application`; the public
//! `impl Application` surface delegates to this module.

use anyhow::{Context, anyhow};
use serde_json::{Map as JsonMap, Value as JsonValue, json};

use super::catalog::{
    build_provider_auth_patch_value_for_save, build_provider_auth_value_for_save,
    build_provider_model_adapter_patch_for_save, build_provider_patch_value_for_save,
    canonical_provider_model_id, catalog_lookup_candidates,
    catalog_model_to_provider_model_overlay, preferred_catalog_model_for_lookup_ids,
    preferred_catalog_model_for_provider_model, provider_adapter_identity_patch_fields,
    provider_auth_required_adapter_settings, provider_model_catalog_lookup_candidates,
    provider_model_json_for_model_id, provider_model_overlay_to_json,
    provider_model_selection_contains, provider_model_settings_path, provider_settings_path,
    quoted_settings_segment, required_provider_save_field, required_trimmed,
    validate_provider_adapter_identity_edit,
};
use crate::Application;
use crate::provider_queries::provider_adapter_models_response;
use agena_domain::ProviderId;
use agena_provider::draft::ProviderConfigDraft;
use agena_provider::draft::{
    ProviderStudioSaveError, ProviderStudioSaveField, ProviderStudioSaveResult,
    ProviderStudioSaveValidationError,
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
        .list_provider_draft_models(request)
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
    let settings = read_file_provider_settings(app, "providers".to_owned()).await?;
    let mut providers = match settings.value {
        JsonValue::Object(providers) => providers,
        JsonValue::Null => JsonMap::new(),
        _ => return Err(ProviderStudioSaveError::ExistingProviderSettingsMustBeObject),
    };
    let existing_base_id = draft.source_provider_id.as_deref().unwrap_or(provider_id);
    let renaming = existing_base_id != provider_id;
    if renaming
        && providers
            .get(provider_id)
            .is_some_and(|value| !value.is_null())
    {
        return Err(ProviderStudioSaveError::other(anyhow!(
            "provider `{provider_id}` already exists; rename it to a different id"
        )));
    }
    let selected = selected_adapter_ids
        .iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned)
        .collect::<std::collections::BTreeSet<_>>();
    draft
        .validate_for_adapters_for_save(&selected)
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
    // Start with the saved provider so every field outside the draft survives a rename.
    let mut provider_value = providers
        .remove(existing_base_id)
        .filter(|value| !value.is_null())
        .unwrap_or_else(|| JsonValue::Object(JsonMap::new()));
    let provider_object = provider_value
        .as_object_mut()
        .ok_or(ProviderStudioSaveError::ExistingProviderSettingsMustBeObject)?;
    let existing_auth = provider_object.remove("auth");
    let auth = build_provider_auth_value_for_save(&draft, existing_auth.as_ref())?;
    provider_object.remove("defaults");
    let mut adapters = match provider_object.remove("adapters") {
        Some(JsonValue::Object(adapters)) => adapters,
        Some(JsonValue::Null) | None => JsonMap::new(),
        Some(_) => {
            return Err(ProviderStudioSaveError::ConfiguredProviderAdapterSettingsMustBeObject);
        }
    };
    let known_adapter_ids =
        configured_provider_adapter_ids(app, draft.source_provider_id.as_deref());
    for adapter_id in known_adapter_ids
        .into_iter()
        .chain(selected.iter().cloned())
        .chain(draft.adapter_identities.keys().cloned())
    {
        adapters.entry(adapter_id).or_insert_with(|| json!({}));
    }

    let project_adapters = if draft.adapter_identities.is_empty() {
        JsonValue::Null
    } else {
        read_project_provider_adapters(app, provider_id).await?
    };
    for (adapter_id, value) in &mut adapters {
        let edit = draft.adapter_identities.get(adapter_id);
        if let Some(edit) = edit {
            validate_provider_adapter_identity_edit(
                &draft,
                adapter_id,
                edit,
                Some(value),
                project_adapters.get(adapter_id),
            )?;
        }
        let adapter = value.as_object_mut().ok_or_else(|| {
            ProviderStudioSaveError::ProviderAdapterMustBeObject {
                adapter_id: adapter_id.clone(),
            }
        })?;
        adapter.insert(
            "enabled".to_owned(),
            JsonValue::Bool(selected.contains(adapter_id)),
        );
        let defaults = provider_auth_required_adapter_settings(
            &draft,
            adapter_id,
            existing_auth.as_ref(),
            Some(adapter),
        );
        adapter.extend(defaults);
        if let Some(edit) = edit {
            for (field, value) in provider_adapter_identity_patch_fields(edit) {
                if value.is_null() {
                    adapter.remove(field);
                } else {
                    adapter.insert(field.to_owned(), value);
                }
            }
        }
    }

    for adapter_models in adapter_model_lists {
        let adapter_id = adapter_models.adapter_id.as_str();
        if adapter_models.failure.is_some() || !selected.contains(adapter_id) {
            continue;
        }

        let adapter = adapters
            .get_mut(adapter_id)
            .and_then(JsonValue::as_object_mut)
            .ok_or_else(|| ProviderStudioSaveError::ProviderAdapterMustBeObject {
                adapter_id: adapter_id.to_owned(),
            })?;
        let existing_models = adapter.get("models").and_then(JsonValue::as_object);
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
                            existing_models.and_then(|models| models.get(model.id.as_str())),
                        )
                    },
                ))
            })
            .collect::<Result<JsonMap<_, _>, _>>()?;
        adapter.insert("models".to_owned(), JsonValue::Object(configured_models));
    }

    provider_object.insert("enabled".to_owned(), JsonValue::Bool(true));
    provider_object.insert("auth".to_owned(), auth);
    provider_object.insert("adapters".to_owned(), JsonValue::Object(adapters));
    let (path, value) = if renaming {
        // Move the provider in a single validated settings write and reload.
        providers.insert(provider_id.to_owned(), provider_value);
        ("providers".to_owned(), JsonValue::Object(providers))
    } else {
        (provider_settings_path(provider_id), provider_value)
    };
    set_provider_settings(app, path, value, settings.revision).await?;
    Ok(ProviderStudioSaveResult::ProviderDraftSaved {
        provider_id: provider_id.to_owned(),
    })
}

fn provider_id_for_adapter_save(
    draft: &ProviderConfigDraft,
) -> std::result::Result<&str, ProviderStudioSaveError> {
    let provider_id = required_provider_save_field(
        draft.provider_id.as_str(),
        ProviderStudioSaveField::ProviderId,
    )
    .map_err(ProviderStudioSaveError::Validation)?;
    if draft
        .source_provider_id
        .as_deref()
        .is_some_and(|source| source.trim() != provider_id)
    {
        return Err(ProviderStudioSaveError::Validation(
            ProviderStudioSaveValidationError::RenameRequiresProviderSave,
        ));
    }
    Ok(provider_id)
}

pub(crate) async fn save_provider_adapter_matches(
    app: &Application,
    draft: ProviderConfigDraft,
    adapter_models: agena_api::resource::ProviderAdapterModelsResource,
) -> std::result::Result<ProviderStudioSaveResult, ProviderStudioSaveError> {
    let mut draft = draft;
    draft.normalize_shape();
    let provider_id = provider_id_for_adapter_save(&draft)?;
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
    let settings = read_file_provider_settings(app, provider_settings_path(provider_id)).await?;
    let existing_adapter = settings
        .value
        .get("adapters")
        .and_then(|adapters| adapters.get(adapter_id));
    if let Some(edit) = draft.adapter_identities.get(adapter_id) {
        let project_adapters = read_project_provider_adapters(app, provider_id).await?;
        validate_provider_adapter_identity_edit(
            &draft,
            adapter_id,
            edit,
            existing_adapter,
            project_adapters.get(adapter_id),
        )?;
    }
    let catalog_entries = app.lookup_model_catalog_models(
        &adapter_models
            .models
            .iter()
            .flat_map(provider_model_catalog_lookup_candidates)
            .collect::<Vec<_>>(),
    );
    let existing_models = existing_adapter.and_then(|adapter| adapter.get("models"));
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
                preserve_existing_model_config(
                    generated,
                    existing_models.and_then(|models| models.get(model_id.as_str())),
                ),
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
    let provider_patch = build_provider_adapter_matches_patch(
        &draft,
        adapter_id,
        configured_models,
        settings.value.get("auth"),
        existing_adapter,
    )?;
    patch_provider_settings_root(
        app,
        json!({ provider_id: provider_patch }),
        settings.revision,
    )
    .await?;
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
    existing_auth: Option<&JsonValue>,
    existing_adapter: Option<&JsonValue>,
) -> std::result::Result<JsonValue, ProviderStudioSaveError> {
    let mut adapter_patch = provider_auth_required_adapter_settings(
        draft,
        adapter_id,
        existing_auth,
        existing_adapter.and_then(JsonValue::as_object),
    );
    adapter_patch.insert("enabled".to_owned(), JsonValue::Bool(true));
    adapter_patch.insert("models".to_owned(), JsonValue::Object(configured_models));
    if let Some(edit) = draft.adapter_identities.get(adapter_id) {
        adapter_patch.extend(
            provider_adapter_identity_patch_fields(edit)
                .map(|(field, value)| (field.to_owned(), value)),
        );
    }
    build_provider_patch_value_for_save(draft, existing_auth, json!({ adapter_id: adapter_patch }))
}

// ---------------------------------------------------------------------------
// settings.rs operations
// ---------------------------------------------------------------------------

async fn read_file_provider_settings(
    app: &Application,
    path: String,
) -> std::result::Result<agena_runtime::ConfigSettingsReadResponse, ProviderStudioSaveError> {
    app.run_blocking(move |app| {
        app.runtime_config_settings()
            .read_file_settings(agena_runtime::ConfigSettingsGetInput {
                target: agena_runtime::ConfigSettingsPathInput { path: Some(path) },
                source: agena_runtime::ConfigSettingsSource::File,
            })
    })
    .await
    .map_err(ProviderStudioSaveError::other)?
    .map_err(provider_studio_save_error_from_settings)
}

async fn read_project_provider_adapters(
    app: &Application,
    provider_id: &str,
) -> std::result::Result<JsonValue, ProviderStudioSaveError> {
    let path = format!("{}.adapters", provider_settings_path(provider_id));
    app.run_blocking(move |app| {
        app.runtime_config_settings().read_project_file_settings(
            agena_runtime::ConfigSettingsGetInput {
                target: agena_runtime::ConfigSettingsPathInput { path: Some(path) },
                source: agena_runtime::ConfigSettingsSource::File,
            },
            None,
        )
    })
    .await
    .map_err(ProviderStudioSaveError::other)?
    .map(|response| response.value)
    .map_err(provider_studio_save_error_from_settings)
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
    let settings = read_file_provider_settings(app, provider_settings_path(provider_id)).await?;
    let existing_auth = settings.value.get("auth");
    let existing_adapter = &settings.value["adapters"][adapter_id];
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
    let adapter_patch = build_provider_model_adapter_patch_for_save(
        &draft,
        existing_auth,
        existing_adapter,
        adapter_id,
        model_id.as_str(),
        model_patch,
    )?;
    patch_provider_settings_root(
        app,
        json!({
            provider_id: {
                "enabled": true,
                "auth": build_provider_auth_patch_value_for_save(&draft, existing_auth)?,
                "adapters": { adapter_id: adapter_patch },
            }
        }),
        settings.revision,
    )
    .await?;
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

    let path = provider_settings_path(provider_id);
    let settings = read_file_provider_settings(app, path.clone()).await?;
    let mut provider_value = settings.value;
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

    set_provider_settings(app, path, provider_value, settings.revision).await?;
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
    let settings = read_file_provider_settings(app, provider_settings_path(provider_id)).await?;
    if !settings.value.is_object() {
        return Err(ProviderStudioSaveError::ExistingProviderSettingsMustBeObject);
    }

    let mut changes = JsonMap::new();
    changes.insert(provider_id.to_owned(), JsonValue::Null);
    patch_provider_settings_root(app, JsonValue::Object(changes), settings.revision).await?;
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

    let path = provider_settings_path(provider_id);
    let settings = read_file_provider_settings(app, path.clone()).await?;
    let mut provider_value = settings.value;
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
        patch_provider_settings_root(app, json!({ provider_id: null }), settings.revision).await?;
        return Ok(ProviderStudioSaveResult::ProviderDeleted {
            provider_id: provider_id.to_owned(),
        });
    }

    set_provider_settings(app, path, provider_value, settings.revision).await?;
    Ok(ProviderStudioSaveResult::AdapterDeleted {
        provider_id: provider_id.to_owned(),
        adapter_id: adapter_id.to_owned(),
        removed_model_count,
    })
}

/// Patch the `providers` root map atomically. Null values delete provider keys
/// before the resulting document is validated.
async fn patch_provider_settings_root(
    app: &Application,
    changes: JsonValue,
    expected_revision: Option<String>,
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
                        expected_revision,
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

async fn set_provider_settings(
    app: &Application,
    path: String,
    provider_value: JsonValue,
    expected_revision: Option<String>,
) -> std::result::Result<agena_runtime::ConfigSettingsEditResponse, ProviderStudioSaveError> {
    let response = app
        .run_blocking(move |app| {
            app.runtime_config_settings()
                .set_file_setting(agena_runtime::ConfigSettingsSetInput {
                    path,
                    value: provider_value,
                    options: agena_runtime::ConfigSettingsEditOptions {
                        expected_revision,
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

#[cfg(test)]
mod tests {
    use super::*;
    use agena_provider::draft::{
        CLINE_API_MODELS_URL, ProviderDraftAdapterIdentityEdit, ProviderDraftAuthKind,
    };
    use agena_provider::{CredentialIssuer, ProviderClientIdentityProfile};

    #[test]
    fn adapter_save_rejects_pending_provider_renames() {
        let mut draft = ProviderConfigDraft::new_empty();
        draft.provider_id = " renamed ".to_owned();
        assert_eq!(provider_id_for_adapter_save(&draft).unwrap(), "renamed");
        draft.source_provider_id = Some(" renamed ".to_owned());
        assert_eq!(provider_id_for_adapter_save(&draft).unwrap(), "renamed");
        draft.source_provider_id = Some(" original ".to_owned());
        let Err(ProviderStudioSaveError::Validation(error)) = provider_id_for_adapter_save(&draft)
        else {
            panic!("expected a provider rename validation error");
        };
        let problem = error.problem();
        assert_eq!(problem.code, "rename_requires_provider_save");
        assert_eq!(problem.field, ProviderStudioSaveField::ProviderId.as_str());
        assert!(problem.message.contains("Save provider (Ctrl+S)"));
    }

    #[test]
    fn responses_identity_is_validated_against_the_backend_being_saved() {
        let mut draft = ProviderConfigDraft::new_empty();
        draft.auth_kind = ProviderDraftAuthKind::Api;
        let adapter_id = "openai_responses";
        let adapter = json!({"backend": "chatgpt_codex"});
        let agena = ProviderDraftAdapterIdentityEdit::Preset {
            profile: ProviderClientIdentityProfile::Agena,
        };
        validate_provider_adapter_identity_edit(&draft, adapter_id, &agena, Some(&adapter), None)
            .unwrap();
        let settings =
            provider_auth_required_adapter_settings(&draft, adapter_id, None, adapter.as_object());
        assert_eq!(settings.get("backend"), Some(&JsonValue::Null));

        draft.auth_kind = ProviderDraftAuthKind::Credential(Some(CredentialIssuer::OpenaiChatgpt));
        let api = json!({"backend": "api"});
        let error =
            validate_provider_adapter_identity_edit(&draft, adapter_id, &agena, Some(&api), None)
                .unwrap_err();
        assert!(matches!(error, ProviderStudioSaveError::Validation(
            ProviderStudioSaveValidationError::UnsupportedClientIdentity {
                adapter_id: id, profile: ProviderClientIdentityProfile::Agena,
            }
        ) if id == adapter_id));
        let settings =
            provider_auth_required_adapter_settings(&draft, adapter_id, None, api.as_object());
        assert_eq!(settings.get("backend"), Some(&json!("chatgpt_codex")));
    }

    #[test]
    fn auth_save_preserves_unexposed_fields_only_for_the_saved_auth_kind() {
        let mut draft = ProviderConfigDraft::new_empty();
        draft.auth_kind = ProviderDraftAuthKind::Api;
        draft.auth.base_url = "https://new.example.test".to_owned();
        let api = json!({
            "subtype": "custom",
            "base_url": "https://old.example.test",
            "api_key": {"kind": "env", "value": "OLD_API_KEY"},
            "protocol_paths": {"openai": "/custom/v1"},
        });
        let patch = build_provider_auth_patch_value_for_save(&draft, Some(&api)).unwrap();
        assert_eq!(patch["protocol_paths"], api["protocol_paths"]);
        assert_eq!(patch["base_url"], json!(draft.auth.base_url));
        assert_eq!(patch["api_key"], JsonValue::Null);
        let full_save = build_provider_auth_value_for_save(&draft, Some(&api)).unwrap();
        let saved: agena_provider::ProviderAuthOverlay = serde_json::from_value(full_save).unwrap();
        assert_eq!(
            saved.protocol_paths.unwrap().openai.as_deref(),
            Some("/custom/v1")
        );

        let gitlab = json!({
            "mode": "api",
            "subtype": "gitlab_api",
            "ai_gateway_url": "https://gateway.example.test",
            "ai_gateway_headers": {"X-Route": "private"},
            "feature_flags": {"duo_agent_platform": false},
        });
        draft.auth_kind = ProviderDraftAuthKind::Gitlab;
        let patch = build_provider_auth_patch_value_for_save(&draft, Some(&gitlab)).unwrap();
        for field in ["ai_gateway_url", "ai_gateway_headers", "feature_flags"] {
            assert_eq!(patch[field], gitlab[field]);
        }

        draft.auth_kind = ProviderDraftAuthKind::ClineApi;
        for (auth, unexposed_keys) in [
            (&api, &["protocol_paths"][..]),
            (
                &gitlab,
                &["ai_gateway_url", "ai_gateway_headers", "feature_flags"][..],
            ),
        ] {
            let patch = build_provider_auth_patch_value_for_save(&draft, Some(auth)).unwrap();
            for key in unexposed_keys {
                assert_eq!(patch[*key], JsonValue::Null);
            }
            let full_save = build_provider_auth_value_for_save(&draft, Some(auth)).unwrap();
            assert_eq!(full_save, json!({"mode": "api", "subtype": "cline_api"}));
            let saved: agena_provider::ProviderAuthOverlay =
                serde_json::from_value(full_save).unwrap();
            assert_eq!(
                saved.subtype,
                Some(agena_provider::ProviderApiSubtype::ClineApi)
            );
        }
    }

    #[test]
    fn adapter_preset_must_be_valid_in_both_configuration_scopes() {
        let mut draft = ProviderConfigDraft::new_empty();
        draft.auth_kind = ProviderDraftAuthKind::Api;
        let adapter_id = "openai_chat_completions";
        let edit = ProviderDraftAdapterIdentityEdit::Preset {
            profile: ProviderClientIdentityProfile::GeminiCli,
        };
        let gemini = json!({"capability_family": "gemini"});
        let openai = json!({"capability_family": "openai"});
        assert!(
            validate_provider_adapter_identity_edit(&draft, adapter_id, &edit, Some(&gemini), None)
                .is_ok()
        );
        for (global, project) in [(&openai, &gemini), (&gemini, &openai)] {
            let error = validate_provider_adapter_identity_edit(
                &draft,
                adapter_id,
                &edit,
                Some(global),
                Some(project),
            )
            .unwrap_err();
            assert!(matches!(
                error,
                ProviderStudioSaveError::Validation(
                    agena_provider::draft::ProviderStudioSaveValidationError::UnsupportedClientIdentity {
                        adapter_id: id,
                        profile: ProviderClientIdentityProfile::GeminiCli,
                    }
                ) if id == adapter_id
            ));
        }
    }

    #[test]
    fn adapter_save_patch_only_contains_intended_adapter_fields() {
        let adapter_id = "openai_chat_completions";
        let mut draft = ProviderConfigDraft::new_empty();
        draft.auth_kind = ProviderDraftAuthKind::ClineApi;
        let existing = json!({
            "models_url": "http://127.0.0.1/models",
            "user_agent": "existing-agent/1",
            "client_identity": "codex",
            "extra_headers": { "x-private": "existing" },
        });
        let cline_auth = json!({"mode": "api", "subtype": "cline_api"});
        let custom_auth = json!({"mode": "api", "subtype": "custom"});
        let adapter_patch = |draft: &ProviderConfigDraft, auth, existing| {
            let patch = build_provider_adapter_matches_patch(
                draft,
                adapter_id,
                JsonMap::new(),
                auth,
                existing,
            )
            .expect("valid adapter save patch");
            patch["adapters"].clone()
        };
        assert_eq!(
            adapter_patch(&draft, None, None),
            json!({ adapter_id: {"enabled": true, "models": {}, "models_url": CLINE_API_MODELS_URL} })
        );
        assert_eq!(
            adapter_patch(&draft, Some(&custom_auth), Some(&existing)),
            json!({ adapter_id: {"enabled": true, "models": {}, "models_url": CLINE_API_MODELS_URL} })
        );
        assert_eq!(
            adapter_patch(&draft, Some(&cline_auth), Some(&existing)),
            json!({ adapter_id: {"enabled": true, "models": {}} })
        );

        for (edit, profile, user_agent) in [
            (
                ProviderDraftAdapterIdentityEdit::Default,
                JsonValue::Null,
                JsonValue::Null,
            ),
            (
                ProviderDraftAdapterIdentityEdit::Preset {
                    profile: ProviderClientIdentityProfile::Codex,
                },
                json!("codex"),
                JsonValue::Null,
            ),
            (
                ProviderDraftAdapterIdentityEdit::Custom {
                    user_agent: "  editor-agent/2  ".to_owned(),
                },
                JsonValue::Null,
                json!("editor-agent/2"),
            ),
        ] {
            draft.adapter_identities.insert(adapter_id.to_owned(), edit);
            assert_eq!(
                adapter_patch(&draft, Some(&cline_auth), Some(&existing)),
                json!({ adapter_id: {
                    "enabled": true, "models": {}, "client_identity": profile, "user_agent": user_agent,
                } })
            );
        }
        assert_eq!(
            build_provider_model_adapter_patch_for_save(
                &draft,
                Some(&cline_auth),
                &existing,
                adapter_id,
                "model",
                json!({})
            )
            .unwrap(),
            json!({ "enabled": true, "models": {"model": {}} })
        );
    }
}
