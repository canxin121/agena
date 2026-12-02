//! Application configuration updates and route policy for Provider Studio.

pub(crate) use agena_api::resource::model_catalog::*;
use agena_provider::draft::{
    CLINE_API_MODELS_URL, ProviderConfigDraft, ProviderDraftAdapterIdentityEdit,
    ProviderDraftAuthKind, ProviderStudioSaveError, ProviderStudioSaveField,
    ProviderStudioSaveValidationError, optional_non_empty,
};
use agena_provider::{
    CredentialIssuer, OpenAiResponsesBackendConfig, ProviderCapabilityFamilyConfig,
};
use anyhow::anyhow;
use serde::Deserialize;
use serde_json::{Map as JsonMap, Value as JsonValue, json};

pub(crate) fn build_provider_patch_value_for_save(
    draft: &ProviderConfigDraft,
    existing_auth: Option<&JsonValue>,
    adapters: JsonValue,
) -> std::result::Result<JsonValue, ProviderStudioSaveError> {
    Ok(json!({
        "enabled": true,
        "auth": build_provider_auth_patch_value_for_save(draft, existing_auth)?,
        "network": {
            "request_timeout_secs": draft.request_timeout_secs,
            "connect_timeout_secs": draft.connect_timeout_secs,
        },
        "adapters": adapters,
    }))
}

pub(crate) fn build_provider_auth_patch_value_for_save(
    draft: &ProviderConfigDraft,
    existing_auth: Option<&JsonValue>,
) -> std::result::Result<JsonMap<String, JsonValue>, ProviderStudioSaveError> {
    let JsonValue::Object(mut patch) = serde_json::to_value(draft.to_auth_overlay_for_save()?)
        .map_err(ProviderStudioSaveError::other)?
    else {
        return Err(ProviderStudioSaveError::other(
            "provider auth overlay must serialize as an object",
        ));
    };
    let subtype = optional_non_empty(draft.auth_kind.subtype_label());
    let same_auth = existing_auth
        .filter(|auth| saved_provider_auth_kind(auth) == (draft.auth_kind.mode_label(), subtype));
    for field in [
        "protocol_paths",
        "ai_gateway_url",
        "ai_gateway_headers",
        "feature_flags",
    ] {
        if let Some(auth) = same_auth {
            patch.remove(field);
            if let Some(value) = auth.get(field) {
                patch.insert(field.to_owned(), value.clone());
            }
        } else {
            // Single-adapter and model saves use a merge patch. Null removes the old value.
            patch.insert(field.to_owned(), JsonValue::Null);
        }
    }
    Ok(patch)
}

pub(crate) fn build_provider_auth_value_for_save(
    draft: &ProviderConfigDraft,
    existing_auth: Option<&JsonValue>,
) -> std::result::Result<JsonValue, ProviderStudioSaveError> {
    let mut auth = build_provider_auth_patch_value_for_save(draft, existing_auth)?;
    auth.retain(|_, value| !value.is_null());
    Ok(JsonValue::Object(auth))
}

fn saved_provider_auth_kind(auth: &JsonValue) -> (&str, Option<&str>) {
    let issuer = auth.get("issuer").and_then(JsonValue::as_str);
    let subtype = auth.get("subtype").and_then(JsonValue::as_str);
    let mode = auth
        .get("mode")
        .and_then(JsonValue::as_str)
        .unwrap_or_else(|| {
            // Valid provider definitions may omit the mode and let config infer it.
            if issuer.is_some() {
                "credential"
            } else if subtype.is_some() {
                "api"
            } else {
                "none"
            }
        });
    match mode {
        "api" => (mode, subtype),
        "credential" => (mode, issuer),
        _ => (mode, None),
    }
}

pub(crate) fn provider_auth_required_adapter_settings(
    draft: &ProviderConfigDraft,
    adapter_id: &str,
    existing_auth: Option<&JsonValue>,
    existing_adapter: Option<&JsonMap<String, JsonValue>>,
) -> JsonMap<String, JsonValue> {
    let existing = |field| existing_adapter.and_then(|adapter| adapter.get(field));
    let setting = match (&draft.auth_kind, adapter_id) {
        (ProviderDraftAuthKind::ClineApi, "openai_chat_completions")
            if existing_auth.map(saved_provider_auth_kind) != Some(("api", Some("cline_api")))
                || existing("models_url").is_none_or(JsonValue::is_null) =>
        {
            ("models_url", json!(CLINE_API_MODELS_URL))
        }
        (
            ProviderDraftAuthKind::Credential(Some(CredentialIssuer::OpenaiChatgpt)),
            "openai_responses",
        ) => ("backend", json!(OpenAiResponsesBackendConfig::ChatgptCodex)),
        (_, "openai_responses")
            if existing("backend").and_then(JsonValue::as_str) == Some("chatgpt_codex") =>
        {
            ("backend", JsonValue::Null)
        }
        (
            ProviderDraftAuthKind::Credential(Some(CredentialIssuer::GoogleAdc)),
            "openai_chat_completions",
        ) => (
            "capability_family",
            json!(ProviderCapabilityFamilyConfig::Gemini),
        ),
        _ => return JsonMap::new(),
    };
    JsonMap::from_iter([(setting.0.to_owned(), setting.1)])
}

pub(crate) fn validate_provider_adapter_identity_edit(
    draft: &ProviderConfigDraft,
    adapter_id: &str,
    edit: &ProviderDraftAdapterIdentityEdit,
    file_adapter: Option<&JsonValue>,
    project_adapter: Option<&JsonValue>,
) -> std::result::Result<(), ProviderStudioSaveError> {
    let backend = (adapter_id == "openai_responses").then(|| {
        if draft.auth_kind.credential_issuer() == Some(CredentialIssuer::OpenaiChatgpt) {
            OpenAiResponsesBackendConfig::ChatgptCodex
        } else {
            OpenAiResponsesBackendConfig::Api
        }
    });
    let validate = |project_adapter: Option<&JsonValue>| {
        let setting = |field| {
            project_adapter
                .and_then(|adapter| adapter.get(field))
                .filter(|value| !value.is_null())
                .or_else(|| file_adapter.and_then(|adapter| adapter.get(field)))
                .filter(|value| !value.is_null())
        };
        let capability_family = setting("capability_family")
            .map(ProviderCapabilityFamilyConfig::deserialize)
            .transpose()
            .map_err(ProviderStudioSaveError::other)?;
        draft
            .validate_adapter_identity_edit(adapter_id, edit, backend, capability_family)
            .map_err(ProviderStudioSaveError::Validation)
    };
    // Runtime reload resolves the global file independently of the workspace.
    // Provider Studio writes globally, so the preset must work in both scopes.
    validate(None)?;
    if project_adapter.is_some() {
        validate(project_adapter)?;
    }
    Ok(())
}

pub(crate) fn provider_adapter_identity_patch_fields(
    edit: &ProviderDraftAdapterIdentityEdit,
) -> [(&'static str, JsonValue); 2] {
    let (profile, user_agent) = edit.settings();
    [
        ("client_identity", json!(profile)),
        ("user_agent", json!(user_agent)),
    ]
}

pub(crate) fn provider_model_settings_path(
    provider_id: &str,
    adapter_id: &str,
    model_id: &str,
) -> String {
    format!(
        "providers.{}.adapters.{}.models.{}",
        quoted_settings_segment(provider_id),
        quoted_settings_segment(adapter_id),
        quoted_settings_segment(model_id),
    )
}

/// Return the stable model id used by Agena for one adapter route.
///
/// Anthropic model discovery can return CPA's reversible `claude-fable-5-dd-`
/// aliases, so Provider Studio uses the same stable identity as runtime config.
pub(crate) fn canonical_provider_model_id(adapter_id: &str, model_id: &str) -> String {
    if adapter_id == "anthropic" {
        agena_provider::normalize_anthropic_model_id(model_id)
    } else {
        model_id.to_owned()
    }
}

pub(crate) fn provider_settings_path(provider_id: &str) -> String {
    format!("providers.{}", quoted_settings_segment(provider_id))
}

pub(crate) fn build_provider_model_adapter_patch_for_save(
    draft: &ProviderConfigDraft,
    existing_auth: Option<&JsonValue>,
    existing_adapter: &JsonValue,
    adapter_id: &str,
    model_id: &str,
    model_value: JsonValue,
) -> std::result::Result<JsonValue, ProviderStudioSaveError> {
    if !existing_adapter.is_object() && !existing_adapter.is_null() {
        return Err(ProviderStudioSaveError::ConfiguredProviderAdapterSettingsMustBeObject);
    }
    if existing_adapter
        .get("models")
        .is_some_and(|models| !models.is_object())
    {
        return Err(ProviderStudioSaveError::ConfiguredProviderAdapterModelsMustBeObject);
    }
    let mut adapter = provider_auth_required_adapter_settings(
        draft,
        adapter_id,
        existing_auth,
        existing_adapter.as_object(),
    );
    adapter.insert("enabled".to_owned(), JsonValue::Bool(true));
    adapter.insert("models".to_owned(), json!({ model_id: model_value }));
    Ok(JsonValue::Object(adapter))
}

pub(crate) fn provider_model_selection_contains(
    selected_model_keys: &std::collections::BTreeSet<String>,
    adapter_id: &str,
    model_id: &str,
) -> bool {
    selected_model_keys.contains(format!("{adapter_id}\u{1f}{model_id}").as_str())
}

pub(crate) fn required_provider_save_field(
    value: &str,
    field: ProviderStudioSaveField,
) -> std::result::Result<&str, ProviderStudioSaveValidationError> {
    optional_non_empty(value).ok_or(ProviderStudioSaveValidationError::FieldRequired(field))
}

pub(crate) fn quoted_settings_segment(value: &str) -> String {
    format!("\"{}\"", value.replace('\\', "\\\\").replace('"', "\\\""))
}

/// Required non-empty trimmed value, erroring with a `{field} is required`
/// message otherwise.
pub(crate) fn required_trimmed<'a>(value: &'a str, field: &str) -> anyhow::Result<&'a str> {
    optional_non_empty(value).ok_or_else(|| anyhow!("{field} is required"))
}
