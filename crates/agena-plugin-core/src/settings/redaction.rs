use agena_plugin_host::{
    PluginHost,
    sdk::{SettingsNode, SettingsNodeKind},
};
use serde_json::Value;

const REDACTED: &str = "<redacted>";

pub(super) fn redact_config(config: &mut Value, host: Option<&PluginHost>) {
    if let Some(plugins) = config.get_mut("plugins") {
        let mut contract_for = |id: &str| {
            host?
                .plugin_inspect(id)?
                .manifest?
                .settings
                .map(|contract| contract.root)
        };
        redact_plugin_settings(plugins, &mut contract_for);
    }
    redact_value(config, None, false);
}

fn redact_plugin_settings(
    plugins: &mut Value,
    contract_for: &mut impl FnMut(&str) -> Option<SettingsNode>,
) {
    if let Some(list) = plugins.get_mut("list").and_then(Value::as_object_mut) {
        for (id, entry) in list {
            if let Some(settings) = entry.get_mut("settings") {
                redact_plugin_value(settings, contract_for(id));
            }
        }
    }
    if let Some(profiles) = plugins.get_mut("profiles").and_then(Value::as_object_mut) {
        for profile in profiles.values_mut() {
            if let Some(entries) = profile.get_mut("plugins").and_then(Value::as_object_mut) {
                for (id, entry) in entries {
                    let settings = if entry.get("settings_patch").is_some() {
                        entry.get_mut("settings_patch")
                    } else {
                        entry.pointer_mut("/plugin/settings")
                    };
                    if let Some(settings) = settings {
                        redact_plugin_value(settings, contract_for(id));
                    }
                }
            }
        }
    }
}

fn redact_plugin_value(settings: &mut Value, contract: Option<SettingsNode>) {
    if let Some(contract) = contract {
        redact_schema(settings, &contract);
    } else {
        // The JSON belongs to a plugin whose metadata is unavailable (for
        // example a disabled plugin). Keep the shape so paths remain queryable.
        redact_value(settings, None, true);
    }
}

fn redact_schema(value: &mut Value, node: &SettingsNode) {
    if node.sensitive || node.secret {
        redact_value(value, None, true);
        return;
    }
    match &node.kind {
        SettingsNodeKind::Object { fields } => redact_fields(value, fields),
        SettingsNodeKind::TaggedVariant {
            discriminator,
            variants,
        } => {
            if let Some(variant) = variants
                .iter()
                .find(|variant| value.get(discriminator) == Some(&variant.tag))
            {
                redact_fields(value, &variant.fields);
            } else {
                // Profile merge patches can omit the discriminator.
                for variant in variants {
                    redact_fields(value, &variant.fields);
                }
            }
        }
        SettingsNodeKind::List { item } => {
            if let Some(values) = value.as_array_mut() {
                for value in values {
                    redact_schema(value, item);
                }
            }
        }
        SettingsNodeKind::Record { value: node } => {
            if let Some(entries) = value.as_object_mut() {
                for value in entries.values_mut() {
                    redact_schema(value, node);
                }
            }
        }
        _ => {}
    }
}

fn redact_fields(value: &mut Value, fields: &[SettingsNode]) {
    for field in fields {
        if let Some(value) = value.get_mut(&field.id) {
            redact_schema(value, field);
        }
    }
}

pub(super) fn redact_value(value: &mut Value, key: Option<&str>, sensitive: bool) {
    let inline = value
        .get("kind")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind.eq_ignore_ascii_case("inline"))
        && value.get("value").is_some();
    let credential = key.is_some_and(is_sensitive_key);
    let env_reference = value
        .get("kind")
        .and_then(Value::as_str)
        .is_some_and(|kind| kind.eq_ignore_ascii_case("env"));
    match value {
        Value::Object(object) => {
            for (key, child) in object {
                let hide = sensitive
                    || ((credential && !env_reference || inline) && !(inline && key == "kind"));
                redact_value(child, Some(key), hide);
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_value(item, key, sensitive);
            }
        }
        Value::Null => {}
        _ if sensitive || credential => *value = Value::String(REDACTED.to_owned()),
        Value::String(text) => scrub_url_userinfo(text),
        _ => {}
    }
}

pub(super) fn scrub_url_userinfo(text: &mut String) {
    let mut start = 0;
    while let Some(scheme) = text[start..].find("://") {
        let authority_start = start + scheme + 3;
        let scheme_prefix = text[..authority_start - 3].trim_start();
        let standalone = scheme_prefix
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphabetic)
            && scheme_prefix
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'-' | b'.'));
        let authority_end = text[authority_start..]
            .find(|ch: char| {
                matches!(ch, '/' | '\\' | '?' | '#')
                    || (!standalone && (ch.is_whitespace() || matches!(ch, '"' | '\'' | '`')))
            })
            .map_or(text.len(), |offset| authority_start + offset);
        if let Some(at) = text[authority_start..authority_end].rfind('@') {
            text.replace_range(authority_start..=authority_start + at, "");
        }
        start = authority_start;
    }
}

fn is_sensitive_key(key: &str) -> bool {
    let normalized = key.trim().to_ascii_lowercase().replace(['-', '.'], "_");
    let compact = normalized.replace('_', "");
    matches!(compact.as_str(), "apikey" | "xapikey" | "accesskeyid")
        || matches!(
            normalized.as_str(),
            "credential"
                | "authorization"
                | "proxy_authorization"
                | "token"
                | "secret"
                | "password"
        )
        || normalized.ends_with("_credential")
        || normalized.ends_with("_token")
        || normalized.ends_with("_secret")
        || normalized.starts_with("secret_")
        || normalized.ends_with("_password")
        || normalized.contains("cookie")
        || normalized.contains("signature")
        || compact.contains("privatekey")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn whole_tree_redaction_keeps_proxy_hosts_and_masks_inline_leaves() {
        let mut config = json!({
            "proxy": "socks5://us%40er:pass@localhost:3000",
            "links": ["https://name@example.com/settings", "https://name:pa'ss@example.com", "https://example.com/a@b"],
            "providers": {"example": {
                "access": {"source": {"kind": "inline", "value": {"nested": ["private"]}}},
                "api_key": {"kind": "env", "name": "EXAMPLE_API_KEY"}
            }}
        });
        redact_config(&mut config, None);
        assert_eq!(config["proxy"], "socks5://localhost:3000");
        assert_eq!(
            config["links"],
            json!([
                "https://example.com/settings",
                "https://example.com",
                "https://example.com/a@b"
            ])
        );
        assert_eq!(
            agena_domain::get_json_path(
                &config,
                Some("providers.example.access.source.value.nested.0")
            )
            .unwrap(),
            REDACTED
        );
        assert_eq!(
            config["providers"]["example"]["access"]["source"]["kind"],
            "inline"
        );
        assert_eq!(
            config["providers"]["example"]["api_key"]["name"],
            "EXAMPLE_API_KEY"
        );
    }

    #[test]
    fn plugin_metadata_redacts_unremarkable_fields_in_records_and_profiles() {
        let contract =
            agena_plugin_host::sdk::macro_support::settings_contract_from_schema(json!({
                "type": "object",
                "properties": {
                    "alias": {"type":"string", "x-agena-sensitive":true},
                    "credential_refs": {
                        "type":"object",
                        "additionalProperties":{"type":"string", "x-agena-secret-reference":true}
                    },
                    "enabled": {"type":"boolean"}
                }
            }))
            .unwrap();
        let mut plugins = json!({
            "list": {"test.plugin": {"settings": {"alias":"private","credential_refs":{"entry":"ref"},"enabled":true}}},
            "profiles": {"dev": {"plugins": {"test.plugin": {
                "action":"patch",
                "settings_patch":{"alias":"override","enabled":true}
            }}}}
        });
        redact_plugin_settings(&mut plugins, &mut |_| Some(contract.root.clone()));
        let settings = &plugins["list"]["test.plugin"]["settings"];
        assert_eq!(settings["alias"], REDACTED);
        assert_eq!(settings["credential_refs"]["entry"], REDACTED);
        assert_eq!(settings["enabled"], true);
        assert_eq!(
            plugins["profiles"]["dev"]["plugins"]["test.plugin"]["settings_patch"]["alias"],
            REDACTED
        );
    }
}
