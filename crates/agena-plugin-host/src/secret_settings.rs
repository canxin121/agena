//! Generic encrypted secret-backed storage helpers for plugin `SettingsContract`
//! fields marked `sensitive: true` (and `secret: false`).

use agena_plugin_sdk::{PluginKey, SettingsContract, SettingsNode, SettingsNodeKind};
use agena_secret_store::{FileSecretStore, SecretStore};
use serde_json::{Map, Value};

/// Masked sentinel returned by settings APIs when a sensitive field has a value
/// stored in the encrypted plugin secret store. Submitting this sentinel back
/// preserves the stored secret without writing plaintext to config files.
pub const STORED_SENSITIVE_SENTINEL: &str =
    "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";

/// Namespace shared with `agena_runtime_plugins::plugins::storage::PluginFileSecretStore`.
pub const PLUGIN_SECRETS_NAMESPACE: &str = "agena.plugin";

/// Derive the secret-store name (within a plugin's isolated prefix) for a
/// settings contract field path (e.g. `"/api_key"` -> `"settings/api_key"`).
pub fn plugin_settings_secret_name(field_path: &str) -> String {
    let trimmed = field_path.trim().trim_start_matches('/');
    format!("settings/{trimmed}")
}

/// Exact full key stored inside `FileSecretStore::new(PLUGIN_SECRETS_NAMESPACE)`,
/// matching `PluginFileSecretStore::secret_key`.
pub fn plugin_secret_full_key(plugin_id: &PluginKey, name: &str) -> String {
    format!(
        "plugin/{}/{name}",
        hex::encode(plugin_id.to_string().as_bytes())
    )
}

/// Return `true` when `value` is the masked [`STORED_SENSITIVE_SENTINEL`]
/// string (or a single-element array containing it).
pub fn is_sentinel_value(value: &Value) -> bool {
    match value {
        Value::String(text) => text == STORED_SENSITIVE_SENTINEL,
        Value::Array(items) => {
            items.len() == 1
                && items[0]
                    .as_str()
                    .is_some_and(|text| text == STORED_SENSITIVE_SENTINEL)
        }
        _ => false,
    }
}

/// Hydrate encrypted sensitive settings into a transient settings copy before
/// contract validation at plugin load time. The returned value is never
/// persisted or returned to callers.
pub(crate) fn hydrate_settings_for_validation(
    plugin_key: &PluginKey,
    contract: &SettingsContract,
    persisted: &Value,
) -> Value {
    let mut sensitive_nodes = Vec::new();
    collect_sensitive_settings_nodes(&contract.root, &mut sensitive_nodes);
    let mut hydrated = persisted.clone();
    if sensitive_nodes.is_empty() {
        return hydrated;
    }
    let store = FileSecretStore::new(PLUGIN_SECRETS_NAMESPACE);
    for node in sensitive_nodes {
        if get_json_path(&hydrated, &node.path).is_some_and(|value| !value.is_null()) {
            continue;
        }
        let secret_name = plugin_settings_secret_name(&node.path);
        let full_key = plugin_secret_full_key(plugin_key, &secret_name);
        if let Ok(Some(raw)) = store.get_secret(&full_key)
            && !raw.is_empty()
        {
            let decoded = serde_json::from_str::<Value>(&raw).unwrap_or(Value::String(raw));
            set_json_path(&mut hydrated, &node.path, decoded);
        }
    }
    hydrated
}

fn collect_sensitive_settings_nodes<'a>(node: &'a SettingsNode, out: &mut Vec<&'a SettingsNode>) {
    if node.sensitive && !node.secret && !node.path.is_empty() {
        out.push(node);
        return;
    }
    if let SettingsNodeKind::Object { fields } = &node.kind {
        for field in fields {
            collect_sensitive_settings_nodes(field, out);
        }
    }
}

fn get_json_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cursor = root;
    for segment in path
        .trim()
        .trim_start_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
    {
        cursor = cursor.as_object()?.get(segment)?;
    }
    Some(cursor)
}

fn set_json_path(root: &mut Value, path: &str, value: Value) {
    let segments: Vec<&str> = path
        .trim()
        .trim_start_matches('/')
        .split('/')
        .filter(|s| !s.is_empty())
        .collect();
    if segments.is_empty() {
        *root = value;
        return;
    }
    if !root.is_object() {
        *root = Value::Object(Map::new());
    }
    let mut cursor = root;
    for segment in &segments[..segments.len() - 1] {
        let map = cursor.as_object_mut().expect("object cursor");
        cursor = map
            .entry((*segment).to_owned())
            .or_insert_with(|| Value::Object(Map::new()));
        if !cursor.is_object() {
            *cursor = Value::Object(Map::new());
        }
    }
    if let Some(map) = cursor.as_object_mut() {
        map.insert(segments[segments.len() - 1].to_owned(), value);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn secret_key_derivation_and_sentinel_detection_are_consistent() {
        let key: PluginKey = "acme.demo".parse().unwrap();
        assert_eq!(
            plugin_settings_secret_name("/api/token"),
            "settings/api/token"
        );
        assert_eq!(
            plugin_secret_full_key(&key, "settings/api_key"),
            format!("plugin/{}/settings/api_key", hex::encode(b"acme.demo"))
        );
        assert!(is_sentinel_value(&json!(STORED_SENSITIVE_SENTINEL)));
        assert!(is_sentinel_value(&json!([STORED_SENSITIVE_SENTINEL])));
        assert!(!is_sentinel_value(&json!("real-secret")));
        assert!(!is_sentinel_value(&json!([
            STORED_SENSITIVE_SENTINEL,
            "extra"
        ])));
    }
}
