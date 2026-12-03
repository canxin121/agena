use std::collections::BTreeMap;

use agena_plugin_contracts::{SettingsContract, SettingsNode, SettingsNodeKind};
use agena_provider::is_sensitive_auth_config_key;

use crate::{ChoiceItem, I18n, JsonValue, UiFailure, UiResult, choice_item_with_value, ui_text};

pub(crate) type AuthValues = BTreeMap<String, JsonValue>;

pub(crate) fn auth_schema_fields(schema: &SettingsContract) -> &[SettingsNode] {
    match &schema.root.kind {
        SettingsNodeKind::Object { fields } if !secret_setting(&schema.root) => fields,
        _ => std::slice::from_ref(&schema.root),
    }
}

pub(crate) fn secret_setting(node: &SettingsNode) -> bool {
    node.sensitive
        || node.secret
        || matches!(node.kind, SettingsNodeKind::SecretReference)
        || is_sensitive_auth_config_key(&node.id)
}

pub(crate) fn masked_setting(node: &SettingsNode) -> bool {
    secret_setting(node)
        || match &node.kind {
            SettingsNodeKind::Object { fields } => fields.iter().any(masked_setting),
            SettingsNodeKind::List { item } => masked_setting(item),
            SettingsNodeKind::Record { value } => masked_setting(value),
            SettingsNodeKind::TaggedVariant { variants, .. } => variants
                .iter()
                .flat_map(|variant| &variant.fields)
                .any(masked_setting),
            _ => false,
        }
}

pub(crate) fn auth_setting_choices(i18n: &I18n, node: &SettingsNode) -> Option<Vec<ChoiceItem>> {
    if masked_setting(node) {
        return None;
    }
    match &node.kind {
        SettingsNodeKind::Boolean => Some(
            [true, false]
                .into_iter()
                .map(|value| {
                    choice_item_with_value(
                        ui_text::t(i18n, if value { "value-yes" } else { "value-no" }),
                        value.to_string(),
                        &node.description,
                    )
                })
                .collect(),
        ),
        SettingsNodeKind::Choice { options } => Some(
            options
                .iter()
                .map(|option| {
                    choice_item_with_value(
                        &option.title,
                        option.value.to_string(),
                        &option.description,
                    )
                })
                .collect(),
        ),
        _ => None,
    }
}

pub(crate) fn auth_setting_input(values: &AuthValues, node: &SettingsNode) -> String {
    if node.path.is_empty() {
        return JsonValue::Object(values.clone().into_iter().collect()).to_string();
    }
    values
        .get(&node.id)
        .map_or_else(String::new, |value| match &node.kind {
            SettingsNodeKind::Text
            | SettingsNodeKind::SecretReference
            | SettingsNodeKind::Path { .. }
            | SettingsNodeKind::Url
            | SettingsNodeKind::Duration => value.as_str().unwrap_or_default().to_owned(),
            _ => value.to_string(),
        })
}

pub(crate) fn auth_setting_display(
    i18n: &I18n,
    values: &AuthValues,
    node: &SettingsNode,
) -> String {
    if !node.path.is_empty() && !values.contains_key(&node.id) {
        return ui_text::t(i18n, "value-unset");
    }
    if masked_setting(node) {
        return "••••••••".to_owned();
    }
    match (&node.kind, values.get(&node.id)) {
        (SettingsNodeKind::Choice { options }, Some(value)) => options
            .iter()
            .find(|option| option.value == *value)
            .map(|option| option.title.clone())
            .unwrap_or_else(|| value.to_string()),
        (SettingsNodeKind::Boolean, Some(JsonValue::Bool(value))) => {
            ui_text::t(i18n, if *value { "value-yes" } else { "value-no" })
        }
        _ => auth_setting_input(values, node),
    }
}

pub(crate) fn auth_setting_prompt(i18n: &I18n, node: &SettingsNode) -> String {
    let mut prompt = i18n.text_args(
        "overlay-provider-studio-edit-prompt",
        &agena_tui::fl_args!("field" => node.title.as_str()),
    );
    if !node.description.is_empty() {
        prompt.push('\n');
        prompt.push_str(&node.description);
    }
    if matches!(&node.kind, SettingsNodeKind::Record { value } if matches!(value.kind, SettingsNodeKind::Text))
    {
        prompt.push('\n');
        prompt.push_str(&i18n.text("overlay-provider-studio-string-map-input"));
    }
    prompt
}

pub(crate) fn auth_schema_defaults(schema: &SettingsContract) -> AuthValues {
    let mut defaults: AuthValues = schema
        .root
        .default
        .as_ref()
        .and_then(JsonValue::as_object)
        .map(|values| {
            values
                .iter()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect()
        })
        .unwrap_or_default();
    if let SettingsNodeKind::Object { fields } = &schema.root.kind {
        for field in fields {
            if let Some(default) = &field.default {
                defaults
                    .entry(field.id.clone())
                    .or_insert_with(|| default.clone());
            }
        }
    }
    defaults
}

pub(crate) fn initial_auth_config(schema: &SettingsContract) -> AuthValues {
    let mut defaults = auth_schema_defaults(schema);
    retain_public_auth_config(schema, &mut defaults);
    defaults
}

pub(crate) fn retain_public_auth_config(schema: &SettingsContract, config: &mut AuthValues) {
    if secret_setting(&schema.root) {
        config.clear();
        return;
    }
    config.retain(|name, value| {
        !is_sensitive_auth_config_key(name)
            && !secret_keys_in_value(value)
            && auth_schema_fields(schema)
                .iter()
                .find(|node| node.id == *name)
                .is_none_or(|node| !contains_secret_setting(node, value))
    });
    if !matches!(schema.root.kind, SettingsNodeKind::Object { .. })
        && contains_secret_setting(
            &schema.root,
            &JsonValue::Object(config.clone().into_iter().collect()),
        )
    {
        config.clear();
    }
}

pub(crate) fn edit_auth_setting(
    i18n: &I18n,
    values: &mut AuthValues,
    node: &SettingsNode,
    input: &str,
    config: bool,
) -> UiResult<()> {
    let invalid = || {
        UiFailure::message(i18n.text_args(
            "flash-provider-studio-invalid-setting",
            &agena_tui::fl_args!("field" => node.title.as_str()),
        ))
    };
    if config && secret_setting(node) {
        return Err(invalid());
    }
    if !node.path.is_empty() && !node.required && input.is_empty() {
        values.remove(&node.id);
        return Ok(());
    }

    let value = parse_setting(node, input).ok_or_else(invalid)?;
    if config && (secret_keys_in_value(&value) || contains_secret_setting(node, &value)) {
        return Err(invalid());
    }
    if node.path.is_empty() {
        SettingsContract::new(node.clone())
            .validate_value(&value)
            .map_err(|_| invalid())?;
        let JsonValue::Object(object) = value else {
            return Err(invalid());
        };
        *values = object.into_iter().collect();
    } else {
        // Validate this field independently so several required fields can be
        // edited one at a time. The full contract is checked on submission.
        let mut root = SettingsNode::root_object("Form", "");
        root.kind = SettingsNodeKind::Object {
            fields: vec![node.clone()],
        };
        let object = serde_json::json!({ (&node.id): &value });
        SettingsContract::new(root)
            .validate_value(&object)
            .map_err(|_| invalid())?;
        values.insert(node.id.clone(), value);
    }
    Ok(())
}

fn parse_setting(node: &SettingsNode, input: &str) -> Option<JsonValue> {
    match &node.kind {
        SettingsNodeKind::Text
        | SettingsNodeKind::SecretReference
        | SettingsNodeKind::Path { .. }
        | SettingsNodeKind::Url
        | SettingsNodeKind::Duration => Some(JsonValue::String(input.to_owned())),
        SettingsNodeKind::Record { value }
            if matches!(value.kind, SettingsNodeKind::Text)
                && !input.trim_start().starts_with('{') =>
        {
            let mut record = serde_json::Map::new();
            for entry in input.split([',', '\n']) {
                let (key, value) = entry.split_once('=')?;
                let key = key.trim();
                if key.is_empty() || record.contains_key(key) {
                    return None;
                }
                record.insert(key.to_owned(), JsonValue::String(value.trim().to_owned()));
            }
            Some(JsonValue::Object(record))
        }
        _ => serde_json::from_str(input).ok(),
    }
}

fn secret_keys_in_value(value: &JsonValue) -> bool {
    match value {
        JsonValue::Object(entries) => entries
            .iter()
            .any(|(key, value)| is_sensitive_auth_config_key(key) || secret_keys_in_value(value)),
        JsonValue::Array(entries) => entries.iter().any(secret_keys_in_value),
        _ => false,
    }
}

fn contains_secret_setting(node: &SettingsNode, value: &JsonValue) -> bool {
    if secret_setting(node) {
        return true;
    }
    let field_has_secret = |field: &SettingsNode| {
        value
            .get(&field.id)
            .is_some_and(|value| contains_secret_setting(field, value))
    };
    match &node.kind {
        SettingsNodeKind::Object { fields } => fields.iter().any(field_has_secret),
        SettingsNodeKind::List { item } => value.as_array().is_some_and(|values| {
            values
                .iter()
                .any(|value| contains_secret_setting(item, value))
        }),
        SettingsNodeKind::Record { value: entry } => value.as_object().is_some_and(|values| {
            values
                .values()
                .any(|value| contains_secret_setting(entry, value))
        }),
        SettingsNodeKind::TaggedVariant {
            discriminator,
            variants,
        } => variants
            .iter()
            .filter(|variant| value.get(discriminator) == Some(&variant.tag))
            .flat_map(|variant| &variant.fields)
            .any(field_has_secret),
        _ => false,
    }
}
