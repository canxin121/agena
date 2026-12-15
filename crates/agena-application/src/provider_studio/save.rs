//! Provider Studio save/delete operations and configuration helpers.
//!
//! The operations are free functions over `&Application`; the public
//! `impl Application` surface delegates to this module.

use std::collections::BTreeSet;

use agena_api::management::provider::{
    ProviderAdapterModelsResource, ProviderStudioDeleteAdapterRequest,
    ProviderStudioDeleteModelRequest, ProviderStudioDeleteProviderRequest,
    ProviderStudioModelDraftRequest, ProviderStudioModelDraftResponse,
    ProviderStudioSaveAdapterRequest, ProviderStudioSaveDraftRequest,
    ProviderStudioSaveModelRequest, ProviderStudioSaveResult,
    ProviderStudioValidationField as Field,
};
use agena_plugin_host::sdk::{SettingsNode, SettingsNodeKind};
use agena_provider::{
    AuthMethodId, CredentialId, CredentialLifecycleState, ProviderAdapterDraft,
    ProviderAuthOverlay, ProviderConfigDraft, ProviderDraftValidationError,
    ResolvedProviderModelConfig, validate_provider_draft,
};
use agena_runtime::{
    ConfigSettingsDeleteInput, ConfigSettingsEditOptions, ConfigSettingsEditResponse,
    ConfigSettingsGetInput, ConfigSettingsPathInput, ConfigSettingsReadResponse,
    ConfigSettingsSetInput, ConfigSettingsSource, RuntimeConfigSettingsError,
    RuntimeProviderAuthError,
};
use anyhow::anyhow;
use serde_json::{Map as JsonMap, Value as JsonValue, json};

use super::catalog::{
    canonical_provider_model_id, catalog_lookup_candidates,
    catalog_model_to_provider_model_overlay, preferred_catalog_model_for_lookup_ids,
    preferred_catalog_model_for_provider_model, provider_model_catalog_lookup_candidates,
    provider_model_json_for_model_id, provider_model_overlay_to_json, provider_model_settings_path,
    provider_settings_path, quoted_settings_segment,
};
use super::{ProviderStudioSaveError, json_pointer_segment};
use crate::application::provider_auth_credential_error;
use crate::{Application, ApplicationError};

type JsonObject = JsonMap<String, JsonValue>;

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

pub(crate) fn provider_model_draft(
    app: &Application,
    req: ProviderStudioModelDraftRequest,
) -> Result<ProviderStudioModelDraftResponse, ApplicationError> {
    let ProviderStudioModelDraftRequest {
        draft,
        adapter_id,
        model_id,
        provider_model,
    } = req;
    let provider_model = provider_model.as_ref();
    let adapter_id = required_field(
        &adapter_id,
        Field::Adapter,
        "/adapter_id",
        "An adapter ID is required.",
    )?;
    let model_id = required_field(
        &model_id,
        Field::Model,
        "/model_id",
        "A model ID is required.",
    )?;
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
                ApplicationError::internal(format!(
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
            ApplicationError::internal_error_with_context(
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
                ApplicationError::internal_error_with_context(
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
                ApplicationError::internal_error_with_context(
                    "failed to serialize provider model settings",
                    &error,
                )
            })?
    };

    Ok(ProviderStudioModelDraftResponse {
        value,
        catalog_defaults,
        catalog_model_id,
    })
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

pub(crate) async fn save_provider_draft(
    app: &Application,
    req: ProviderStudioSaveDraftRequest,
) -> Result<ProviderStudioSaveResult, ProviderStudioSaveError> {
    let ProviderStudioSaveDraftRequest {
        mut draft,
        adapter_models,
        selected_adapter_ids,
        selected_model_keys,
        model_config_values,
    } = req;
    let selected = selected_adapter_ids
        .iter()
        .map(|id| id.trim())
        .filter(|id| !id.is_empty())
        .collect::<BTreeSet<_>>();
    for &adapter_id in &selected {
        draft.adapters.entry(adapter_id.to_owned()).or_default();
    }
    validate_draft(app, &draft)?;

    let provider_id = draft.provider_id.trim();
    let source_id = draft
        .source_provider_id
        .as_deref()
        .map(str::trim)
        .unwrap_or(provider_id);
    let _edit = app.provider_config_edits.lock().await;
    let settings = read_file_provider_settings(app, "providers".to_owned()).await?;
    let mut providers = settings_object(settings.value, Field::General, "/providers")?;
    if source_id != provider_id && providers.contains_key(provider_id) {
        return Err(ApplicationError::conflict("The destination provider already exists.").into());
    }

    let mut adapters = provider_adapters(providers.get(source_id))?;
    for (adapter_id, draft) in &draft.adapters {
        edit_adapter(&mut adapters, adapter_id, Some(draft))?;
    }
    if !selected.is_empty() {
        for (id, adapter) in &mut adapters {
            let adapter = adapter_object(adapter, id)?;
            adapter.insert("enabled".to_owned(), json!(selected.contains(id.as_str())));
        }
    }

    let catalog_entries = catalog_entries_for_models(app, &adapter_models);
    for listing in &adapter_models {
        let adapter_id = &listing.adapter_id;
        if !selected.contains(adapter_id.as_str()) {
            continue;
        }
        let has_selected_models = listing.models.iter().any(|model| {
            let selection_key = format!("{}\u{1f}{}", adapter_id, model.id);
            selected_model_keys.contains(&selection_key)
        });
        if listing.failure.is_some() && !has_selected_models {
            continue;
        }
        let adapter = edit_adapter(&mut adapters, adapter_id, None)?;
        let mut configured = if listing.failure.is_some() {
            adapter
                .get("models")
                .and_then(JsonValue::as_object)
                .cloned()
                .unwrap_or_default()
        } else {
            JsonObject::new()
        };
        for model in &listing.models {
            let selection_key = format!("{}\u{1f}{}", adapter_id, model.id);
            if !selected_model_keys.contains(&selection_key) {
                continue;
            }
            let model_id = canonical_provider_model_id(adapter_id, &model.id);
            let value = if let Some(explicit) = model_config_values.get(&selection_key) {
                model_value_for_save(explicit.clone(), adapter_id, &model_id)?
            } else {
                let generated =
                    generated_provider_model_settings(&catalog_entries, &model_id, model)
                        .map_err(|error| ApplicationError::internal_error(&error))?;
                preserve_existing_model_config(
                    generated,
                    adapter
                        .get("models")
                        .and_then(|models| models.get(&model_id)),
                )
            };
            configured.insert(model_id, value);
        }
        adapter.insert("models".to_owned(), JsonValue::Object(configured));
    }

    let provider_value = provider_value_for_save(&draft, adapters)?;
    let (path, value) = if source_id == provider_id {
        (provider_settings_path(provider_id), provider_value)
    } else {
        // Publish a rename in one revision-checked settings write.
        providers.remove(source_id);
        providers.insert(provider_id.to_owned(), provider_value);
        ("providers".to_owned(), JsonValue::Object(providers))
    };
    let promoted_credential_id =
        save_with_credential(app, &draft, path, value, settings.revision).await?;
    Ok(ProviderStudioSaveResult::ProviderDraftSaved {
        provider_id: provider_id.to_owned(),
        promoted_credential_id,
    })
}

pub(crate) async fn save_provider_adapter(
    app: &Application,
    req: ProviderStudioSaveAdapterRequest,
) -> Result<ProviderStudioSaveResult, ProviderStudioSaveError> {
    let ProviderStudioSaveAdapterRequest {
        mut draft,
        adapter: listing,
    } = req;
    let adapter_id = prepare_adapter_edit(app, &mut draft, &listing.adapter_id)?;
    let provider_id = draft.provider_id.trim();
    let path = provider_settings_path(provider_id);
    let _edit = app.provider_config_edits.lock().await;
    let settings = read_file_provider_settings(app, path.clone()).await?;
    let mut adapters = provider_adapters(Some(&settings.value))?;
    let adapter = edit_adapter(&mut adapters, adapter_id, draft.adapters.get(adapter_id))?;
    adapter.insert("enabled".to_owned(), json!(true));

    let catalog_entries = catalog_entries_for_models(app, std::slice::from_ref(&listing));
    let models = adapter_models(adapter, adapter_id)?;
    for model in &listing.models {
        let model_id = canonical_provider_model_id(adapter_id, &model.id);
        let generated = generated_provider_model_settings(&catalog_entries, &model_id, model)
            .map_err(|error| ApplicationError::internal_error(&error))?;
        let value = preserve_existing_model_config(generated, models.get(&model_id));
        models.insert(model_id, value);
    }
    let value = provider_value_for_save(&draft, adapters)?;
    save_with_credential(app, &draft, path, value, settings.revision).await?;
    Ok(ProviderStudioSaveResult::AdapterSaved {
        provider_id: provider_id.to_owned(),
        adapter_id: adapter_id.to_owned(),
    })
}

pub(crate) async fn save_provider_model(
    app: &Application,
    req: ProviderStudioSaveModelRequest,
) -> Result<ProviderStudioSaveResult, ProviderStudioSaveError> {
    let ProviderStudioSaveModelRequest {
        mut draft,
        adapter_id,
        model_id,
        value,
    } = req;
    let adapter_id = prepare_adapter_edit(app, &mut draft, &adapter_id)?;
    let model_id = required_field(
        &model_id,
        Field::Model,
        "/model_id",
        "A model ID is required.",
    )?;
    let model_id = canonical_provider_model_id(adapter_id, model_id);
    let model_value = model_value_for_save(value, adapter_id, &model_id)?;
    let provider_id = draft.provider_id.trim();
    let path = provider_settings_path(provider_id);
    let _edit = app.provider_config_edits.lock().await;
    let settings = read_file_provider_settings(app, path.clone()).await?;
    let mut adapters = provider_adapters(Some(&settings.value))?;
    let adapter = edit_adapter(&mut adapters, adapter_id, draft.adapters.get(adapter_id))?;
    adapter.insert("enabled".to_owned(), json!(true));
    adapter_models(adapter, adapter_id)?.insert(model_id.clone(), model_value);
    let value = provider_value_for_save(&draft, adapters)?;
    save_with_credential(app, &draft, path, value, settings.revision).await?;
    Ok(ProviderStudioSaveResult::ModelSaved {
        provider_id: provider_id.to_owned(),
        adapter_id: adapter_id.to_owned(),
        model_id,
    })
}

pub(crate) async fn delete_provider_model(
    app: &Application,
    req: ProviderStudioDeleteModelRequest,
) -> Result<ProviderStudioSaveResult, ProviderStudioSaveError> {
    let provider_id = validate_provider_id(&req.draft.provider_id)?;
    let adapter_id = required_field(
        &req.adapter_id,
        Field::Adapter,
        "/adapter_id",
        "An adapter ID is required.",
    )?;
    let model_id = required_field(
        &req.model_id,
        Field::Model,
        "/model_id",
        "A model ID is required.",
    )?;
    let model_id = canonical_provider_model_id(adapter_id, model_id);
    let path = provider_settings_path(provider_id);
    let _edit = app.provider_config_edits.lock().await;
    let settings = read_file_provider_settings(app, path.clone()).await?;
    let mut provider = existing_provider(settings.value)?;
    let mut adapters = provider_adapters(Some(&provider))?;
    let adapter = saved_adapter(&mut adapters, adapter_id)?;
    adapter_models(adapter, adapter_id)?.remove(&model_id);
    provider["adapters"] = JsonValue::Object(adapters);
    set_provider_settings(app, path, provider, settings.revision, false).await?;
    Ok(ProviderStudioSaveResult::ModelDeleted {
        provider_id: provider_id.to_owned(),
        adapter_id: adapter_id.to_owned(),
        model_id,
    })
}

pub(crate) async fn delete_provider(
    app: &Application,
    req: ProviderStudioDeleteProviderRequest,
) -> Result<ProviderStudioSaveResult, ProviderStudioSaveError> {
    let provider_id = validate_provider_id(&req.provider_id)?;
    let _edit = app.provider_config_edits.lock().await;
    let settings = read_file_provider_settings(app, "providers".to_owned()).await?;
    let mut providers = settings_object(settings.value, Field::General, "/providers")?;
    let removed = existing_provider(providers.remove(provider_id).unwrap_or_default())?;
    delete_provider_settings(app, provider_id, settings.revision).await?;

    if req.delete_credential
        && let Some(id) = removed
            .pointer("/auth/credential_id")
            .and_then(JsonValue::as_str)
        && !providers.values().any(|provider| {
            provider
                .pointer("/auth/credential_id")
                .and_then(JsonValue::as_str)
                == Some(id)
        })
    {
        let id: CredentialId = id
            .parse()
            .map_err(|error| ApplicationError::internal_error(&error))?;
        let credential = app
            .provider_auth()
            .get_credential(&id)
            .await
            .map_err(|error| {
                provider_auth_credential_error(
                    error,
                    "failed to read the deleted provider's credential",
                )
            })?;
        // A workspace can still bind this credential after the global entry is removed.
        if credential.is_some_and(|credential| credential.bound_providers.is_empty()) {
            app.provider_auth()
                .delete_credential(&id)
                .await
                .map_err(|error| {
                    provider_auth_credential_error(
                        error,
                        "failed to delete the provider's credential",
                    )
                })?;
        }
    }
    Ok(ProviderStudioSaveResult::ProviderDeleted {
        provider_id: provider_id.to_owned(),
    })
}

pub(crate) async fn delete_provider_adapter(
    app: &Application,
    req: ProviderStudioDeleteAdapterRequest,
) -> Result<ProviderStudioSaveResult, ProviderStudioSaveError> {
    let provider_id = validate_provider_id(&req.draft.provider_id)?;
    let adapter_id = required_field(
        &req.adapter_id,
        Field::Adapter,
        "/adapter_id",
        "An adapter ID is required.",
    )?;
    let path = provider_settings_path(provider_id);
    let _edit = app.provider_config_edits.lock().await;
    let settings = read_file_provider_settings(app, path.clone()).await?;
    let mut provider = existing_provider(settings.value)?;
    let mut adapters = provider_adapters(Some(&provider))?;
    saved_adapter(&mut adapters, adapter_id)?;
    adapters.remove(adapter_id);
    if adapters.is_empty() {
        delete_provider_settings(app, provider_id, settings.revision).await?;
        return Ok(ProviderStudioSaveResult::ProviderDeleted {
            provider_id: provider_id.to_owned(),
        });
    }

    provider["adapters"] = JsonValue::Object(adapters);
    set_provider_settings(app, path, provider, settings.revision, false).await?;
    Ok(ProviderStudioSaveResult::AdapterDeleted {
        provider_id: provider_id.to_owned(),
        adapter_id: adapter_id.to_owned(),
    })
}

pub(crate) async fn bind_provider_credential(
    app: &Application,
    provider_id: &str,
    method_id: &AuthMethodId,
    credential_id: &CredentialId,
) -> Result<bool, ProviderStudioSaveError> {
    if provider_id == "default_selection" {
        return Ok(false);
    }
    let path = provider_settings_path(provider_id);
    let settings = read_file_provider_settings(app, path.clone()).await?;
    if settings.value.is_null() {
        return Ok(false);
    }
    // A concurrent credential deletion can win before the settings edit lock.
    app.get_provider_auth_credential(credential_id).await?;
    let mut provider = existing_provider(settings.value)?;
    let mut auth = match provider.get("auth").filter(|auth| !auth.is_null()) {
        Some(saved) => serde_json::from_value::<ProviderAuthOverlay>(saved.clone())
            .map_err(|error| ApplicationError::internal_error(&error))?,
        None => ProviderAuthOverlay::default(),
    };
    auth.method = Some(method_id.clone());
    auth.credential_id = Some(credential_id.clone());
    provider["auth"] = auth_value(auth)?;
    set_provider_settings(app, path, provider, settings.revision, false).await?;
    Ok(true)
}

fn validate_draft(
    app: &Application,
    draft: &ProviderConfigDraft,
) -> Result<(), ProviderStudioSaveError> {
    let descriptor = app.provider_auth_method(&draft.auth.method);
    validate_provider_draft(draft, descriptor.as_ref())?;
    if draft.provider_id.trim() == "default_selection" {
        return Err(ProviderStudioSaveError::validation(
            Field::ProviderId,
            "/provider_id".to_owned(),
            "This provider ID is reserved for the default selection.",
        ));
    }
    if draft
        .source_provider_id
        .as_deref()
        .is_some_and(|id| id.trim() == "default_selection")
    {
        return Err(ProviderStudioSaveError::validation(
            Field::ProviderId,
            "/source_provider_id".to_owned(),
            "This provider ID is reserved for the default selection.",
        ));
    }
    if let Some(descriptor) = descriptor {
        let config = JsonValue::Object(draft.auth.config.clone().into_iter().collect());
        if let Some(path) =
            sensitive_setting(&descriptor.config_schema.root, &config, "/auth/config")
        {
            return Err(ProviderStudioSaveError::validation(
                Field::AuthConfig,
                path,
                "Store credential material through a provider login flow.",
            ));
        }
    }
    Ok(())
}

fn sensitive_setting(node: &SettingsNode, value: &JsonValue, path: &str) -> Option<String> {
    if (node.sensitive || node.secret)
        && !matches!(node.kind, SettingsNodeKind::SecretReference)
        && !value.is_null()
        && value.as_str() != Some(agena_provider::REDACTED_CONFIG_VALUE)
    {
        return Some(path.to_owned());
    }
    let field_path = |field: &str| format!("{path}/{}", json_pointer_segment(field));
    let visit_fields = |fields: &[SettingsNode]| {
        fields.iter().find_map(|field| {
            sensitive_setting(field, value.get(&field.id)?, &field_path(&field.id))
        })
    };
    match &node.kind {
        SettingsNodeKind::Object { fields } => visit_fields(fields),
        SettingsNodeKind::TaggedVariant {
            discriminator,
            variants,
        } => {
            let tag = value.get(discriminator)?;
            let variant = variants.iter().find(|variant| &variant.tag == tag)?;
            visit_fields(&variant.fields)
        }
        SettingsNodeKind::List { item } => value
            .as_array()?
            .iter()
            .enumerate()
            .find_map(|(index, value)| sensitive_setting(item, value, &format!("{path}/{index}"))),
        SettingsNodeKind::Record { value: node } => value
            .as_object()?
            .iter()
            .find_map(|(key, value)| sensitive_setting(node, value, &field_path(key))),
        _ => None,
    }
}

fn prepare_adapter_edit<'a>(
    app: &Application,
    draft: &mut ProviderConfigDraft,
    adapter_id: &'a str,
) -> Result<&'a str, ProviderStudioSaveError> {
    let adapter_id = required_field(
        adapter_id,
        Field::Adapter,
        "/adapter_id",
        "An adapter ID is required.",
    )?;
    draft.adapters.entry(adapter_id.to_owned()).or_default();
    validate_draft(app, draft)?;
    if draft
        .source_provider_id
        .as_deref()
        .is_some_and(|source| source.trim() != draft.provider_id.trim())
    {
        return Err(ProviderStudioSaveError::validation(
            Field::ProviderId,
            "/provider_id".to_owned(),
            "Save the provider to apply its new ID.",
        ));
    }
    Ok(adapter_id)
}

fn validate_provider_id(id: &str) -> Result<&str, ProviderStudioSaveError> {
    let id = id.trim();
    if id.is_empty()
        || id.contains('/')
        || id.chars().any(char::is_control)
        || id == "default_selection"
    {
        return Err(ProviderDraftValidationError::InvalidProviderId.into());
    }
    Ok(id)
}

fn required_field<'a>(
    value: &'a str,
    field: Field,
    path: &str,
    message: &'static str,
) -> Result<&'a str, ProviderStudioSaveError> {
    let value = value.trim();
    if value.is_empty() {
        return Err(ProviderStudioSaveError::validation(
            field,
            path.to_owned(),
            message,
        ));
    }
    Ok(value)
}

fn catalog_entries_for_models(
    app: &Application,
    listings: &[ProviderAdapterModelsResource],
) -> Vec<crate::dto::CatalogModelResource> {
    let ids = listings
        .iter()
        .flat_map(|listing| listing.models.iter())
        .flat_map(provider_model_catalog_lookup_candidates)
        .collect::<Vec<_>>();
    app.lookup_model_catalog_models(&ids)
}

fn model_value_for_save(
    value: JsonValue,
    adapter_id: &str,
    model_id: &str,
) -> Result<JsonValue, ProviderStudioSaveError> {
    let model = serde_json::from_value::<ResolvedProviderModelConfig>(value).map_err(|error| {
        ProviderStudioSaveError::validation(
            Field::Model,
            format!(
                "/adapters/{}/models/{}",
                json_pointer_segment(adapter_id),
                json_pointer_segment(model_id)
            ),
            error.to_string(),
        )
    })?;
    provider_model_overlay_to_json(model)
        .map_err(|error| ApplicationError::internal_error(&error).into())
}

fn auth_value(auth: ProviderAuthOverlay) -> Result<JsonValue, ProviderStudioSaveError> {
    let has_credential = auth.credential_id.is_some();
    let mut value = serde_json::to_value(auth).map_err(|error| {
        ProviderStudioSaveError::validation(
            Field::AuthConfig,
            "/auth/config".to_owned(),
            error.to_string(),
        )
    })?;
    if !has_credential && let Some(auth) = value.as_object_mut() {
        auth.remove("credential_id");
    }
    Ok(value)
}

fn resolve_auth_config_for_save(
    draft: &ProviderConfigDraft,
) -> std::collections::BTreeMap<String, JsonValue> {
    let mut config = draft.auth.config.clone();
    // On-disk `agena.json` never stores sensitive auth material; strip redacted
    // placeholders so CLI `--set ...inline_api_key=...` overrides continue to
    // apply without polluting `agena.json` with literal `"[REDACTED]"`.
    config.retain(|key, value| {
        !(agena_provider::is_sensitive_auth_config_key(key)
            || value.as_str() == Some(agena_provider::REDACTED_CONFIG_VALUE))
    });
    config
}

fn provider_value_for_save(
    draft: &ProviderConfigDraft,
    adapters: JsonObject,
) -> Result<JsonValue, ProviderStudioSaveError> {
    if adapters.is_empty() {
        return Err(ProviderStudioSaveError::validation(
            Field::Adapter,
            "/adapters".to_owned(),
            "Select at least one provider adapter.",
        ));
    }
    let auth = auth_value(ProviderAuthOverlay {
        method: Some(draft.auth.method.clone()),
        credential_id: draft.auth.credential_id.clone(),
        config: resolve_auth_config_for_save(draft),
    })?;
    let mut provider = json!({
        "enabled": draft.enabled,
        "endpoint": draft.endpoint,
        "auth": auth,
        "network": draft.network,
        "adapters": adapters,
    });
    if let Some(dialect) = &draft.dialect {
        provider["dialect"] = serde_json::to_value(dialect)
            .map_err(|error| ApplicationError::internal_error(&error))?;
    }
    Ok(provider)
}

fn provider_adapters(provider: Option<&JsonValue>) -> Result<JsonObject, ProviderStudioSaveError> {
    settings_object(
        provider
            .and_then(|value| value.get("adapters"))
            .cloned()
            .unwrap_or_default(),
        Field::Adapter,
        "/adapters",
    )
}

fn settings_object(
    value: JsonValue,
    field: Field,
    path: &str,
) -> Result<JsonObject, ProviderStudioSaveError> {
    match value {
        JsonValue::Null => Ok(JsonObject::new()),
        JsonValue::Object(object) => Ok(object),
        _ => Err(ProviderStudioSaveError::validation(
            field,
            path.to_owned(),
            "The saved settings must be a JSON object.",
        )),
    }
}

fn existing_provider(value: JsonValue) -> Result<JsonValue, ApplicationError> {
    if value.is_object() {
        return Ok(value);
    }
    Err(ApplicationError::not_found(
        "The saved provider was not found.",
    ))
}

fn adapter_object<'a>(
    adapter: &'a mut JsonValue,
    adapter_id: &str,
) -> Result<&'a mut JsonObject, ProviderStudioSaveError> {
    adapter.as_object_mut().ok_or_else(|| {
        ProviderStudioSaveError::validation(
            Field::Adapter,
            format!("/adapters/{}", json_pointer_segment(adapter_id)),
            "The saved adapter settings must be a JSON object.",
        )
    })
}

fn saved_adapter<'a>(
    adapters: &'a mut JsonObject,
    adapter_id: &str,
) -> Result<&'a mut JsonObject, ProviderStudioSaveError> {
    let adapter = adapters
        .get_mut(adapter_id)
        .ok_or_else(|| ApplicationError::not_found("The saved adapter was not found."))?;
    adapter_object(adapter, adapter_id)
}

fn edit_adapter<'a>(
    adapters: &'a mut JsonObject,
    adapter_id: &str,
    draft: Option<&ProviderAdapterDraft>,
) -> Result<&'a mut JsonObject, ProviderStudioSaveError> {
    let adapter = adapters
        .entry(adapter_id.to_owned())
        .or_insert_with(|| json!({}));
    let adapter = adapter_object(adapter, adapter_id)?;
    if let Some(draft) = draft {
        let mut patch = serde_json::to_value(&draft.settings)
            .map_err(|error| ApplicationError::internal_error(&error))?;
        // Optional unset fields leave the saved adapter configuration in place.
        let patch = patch.as_object_mut().expect("adapter overlay is an object");
        for (field, value) in std::mem::take(patch) {
            match value {
                JsonValue::Null => {}
                JsonValue::Object(values) if values.is_empty() => {}
                JsonValue::Object(values) => {
                    let saved = adapter.entry(field).or_insert_with(|| json!({}));
                    let saved = adapter_object(saved, adapter_id)?;
                    saved.extend(values);
                }
                value => {
                    adapter.insert(field, value);
                }
            }
        }
        if let Some(edit) = &draft.user_agent_edit {
            if let Some(value) = edit.user_agent() {
                adapter.insert("user_agent".to_owned(), json!(value));
            } else {
                adapter.remove("user_agent");
            }
        }
    }
    Ok(adapter)
}

fn adapter_models<'a>(
    adapter: &'a mut JsonObject,
    adapter_id: &str,
) -> Result<&'a mut JsonObject, ProviderStudioSaveError> {
    adapter
        .entry("models")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| {
            ProviderStudioSaveError::validation(
                Field::Model,
                format!("/adapters/{}/models", json_pointer_segment(adapter_id)),
                "The saved models must be a JSON object.",
            )
        })
}

async fn save_with_credential(
    app: &Application,
    draft: &ProviderConfigDraft,
    path: String,
    value: JsonValue,
    revision: Option<String>,
) -> Result<Option<CredentialId>, ProviderStudioSaveError> {
    let mut promoted = None;
    if let Some(id) = &draft.auth.credential_id {
        let invalid = |message| {
            ProviderStudioSaveError::validation(
                Field::Credential,
                "/auth/credential_id".to_owned(),
                message,
            )
        };
        let missing_credential =
            || invalid("The selected credential is missing or expired. Sign in again.");
        let credential_error = |error, context| match error {
            RuntimeProviderAuthError::NotFound(_) => missing_credential(),
            error => provider_auth_credential_error(error, context).into(),
        };
        let credential = app
            .provider_auth()
            .get_credential(id)
            .await
            .map_err(|error| credential_error(error, "failed to read the provider's credential"))?
            .ok_or_else(missing_credential)?;
        let descriptor = app.provider_auth_method(&draft.auth.method);
        if credential.method_id != draft.auth.method
            || descriptor
                .as_ref()
                .is_some_and(|method| method.owner_plugin != credential.owner_plugin)
        {
            return Err(invalid(
                "The selected credential belongs to a different authentication method.",
            ));
        }
        if matches!(credential.state, CredentialLifecycleState::Staged { .. }) {
            // Check the complete configuration and revision before making an expiring credential active.
            set_provider_settings(app, path.clone(), value.clone(), revision.clone(), true).await?;
        }
        let credential = app
            .provider_auth()
            .promote_staged_credential(id)
            .await
            .map_err(|error| {
                credential_error(error, "failed to promote the provider's credential")
            })?;
        promoted = Some(credential.credential_id);
    }
    set_provider_settings(app, path, value, revision, false).await?;
    Ok(promoted)
}

async fn read_file_provider_settings(
    app: &Application,
    path: String,
) -> Result<ConfigSettingsReadResponse, ProviderStudioSaveError> {
    app.run_blocking(move |app| {
        app.runtime_config_settings()
            .read_file_settings(ConfigSettingsGetInput {
                target: ConfigSettingsPathInput { path: Some(path) },
                source: ConfigSettingsSource::File,
            })
    })
    .await?
    .map_err(settings_error)
}

async fn set_provider_settings(
    app: &Application,
    path: String,
    value: JsonValue,
    expected_revision: Option<String>,
    dry_run: bool,
) -> Result<(), ProviderStudioSaveError> {
    let response = app
        .run_blocking(move |app| {
            app.runtime_config_settings()
                .set_file_setting(ConfigSettingsSetInput {
                    path,
                    value,
                    options: ConfigSettingsEditOptions {
                        expected_revision,
                        dry_run,
                        validate: true,
                        reload: !dry_run,
                    },
                })
        })
        .await?
        .map_err(settings_error)?;
    reload_provider_settings(app, response).await
}

async fn delete_provider_settings(
    app: &Application,
    provider_id: &str,
    expected_revision: Option<String>,
) -> Result<(), ProviderStudioSaveError> {
    let path = provider_settings_path(provider_id);
    let response = app
        .run_blocking(move |app| {
            app.runtime_config_settings()
                .delete_file_setting(ConfigSettingsDeleteInput {
                    path,
                    options: ConfigSettingsEditOptions {
                        expected_revision,
                        dry_run: false,
                        validate: true,
                        reload: true,
                    },
                })
        })
        .await?
        .map_err(settings_error)?;
    reload_provider_settings(app, response).await
}

async fn reload_provider_settings(
    app: &Application,
    response: ConfigSettingsEditResponse,
) -> Result<(), ProviderStudioSaveError> {
    if response.reload_required {
        app.runtime_control().reload().await.map_err(|error| {
            ApplicationError::runtime_control_error_with_context(
                "failed to reload runtime after provider settings change",
                &error,
            )
        })?;
    }
    Ok(())
}

fn settings_error(error: RuntimeConfigSettingsError) -> ProviderStudioSaveError {
    ApplicationError::from_failure_with_diagnostic(error.failure().clone(), error.diagnostic())
        .into()
}
