//! Typed Claude Code `userConfig` schema, `SettingsContract` projection, and
//! encrypted secret-backed resolution across MCP, LSP, hooks, mods, and prompts.

use std::collections::{BTreeMap, BTreeSet};

use agena_domain::claude_channels::ClaudeChannelOptionKind as Kind;
use agena_plugin_sdk::{
    PluginKey, SettingsConstraints, SettingsContract, SettingsNode, SettingsNodeKind,
    SettingsOption, prelude::PathInputKind,
};
use agena_secret_store::{FileSecretStore, SecretStore};
use serde_json::{Map, Value, json};

use super::{MAX_COMPONENT_ENTRIES, mcp};

/// Masked sentinel returned by settings APIs when a sensitive field has a value
/// stored in the encrypted plugin secret store. Submitting this sentinel back
/// preserves the stored secret without writing plaintext to config files.
pub const STORED_SENSITIVE_SENTINEL: &str = "\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}\u{2022}";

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

#[derive(Clone, Debug)]
pub struct UserConfigOption {
    pub kind: Kind,
    pub title: String,
    pub description: String,
    pub required: bool,
    pub sensitive: bool,
    pub multiple: bool,
    pub options: Vec<String>,
    pub default: Option<Value>,
    pub min: Option<f64>,
    pub max: Option<f64>,
}

#[derive(Clone, Debug, Default)]
pub struct ResolvedUserConfig {
    /// Typed JSON values resolved from persisted settings/secrets, env, or defaults
    /// (used by Claude Mods `register(on, options)`).
    pub typed: BTreeMap<String, Value>,
    /// Values explicitly persisted in plugin settings or the encrypted secret store
    /// (takes highest precedence over `user_config_env` and defaults).
    pub persisted_rendered: BTreeMap<String, String>,
    /// Non-sensitive manifest defaults rendered to strings.
    pub defaults_rendered: BTreeMap<String, String>,
    /// Rendered values safe for prompts/roles/skills (`sensitive` keys are `"[redacted]"`).
    pub prompt_options: BTreeMap<String, String>,
    /// Non-empty resolved values for `sensitive` keys (passed to MCP redactors).
    pub sensitive_values: Vec<String>,
}

impl UserConfigOption {
    pub(super) fn from_manifest_entry(key: &str, value: &Value) -> Result<Self, &'static str> {
        let object = value.as_object().ok_or("userConfig entry must be an object")?;
        let kind = match object.get("type") {
            None => Kind::String,
            Some(raw) => serde_json::from_value::<Kind>(raw.clone())
                .map_err(|_| "userConfig option has an unsupported type")?,
        };
        let title = object
            .get("title")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|title| !title.is_empty())
            .unwrap_or(key)
            .to_owned();
        let description = object
            .get("description")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .trim()
            .to_owned();
        let required = object
            .get("required")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let sensitive = object
            .get("sensitive")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let multiple = object
            .get("multiple")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let options = match object.get("options") {
            None => Vec::new(),
            Some(Value::Array(items)) => items
                .iter()
                .map(|item| {
                    item.as_str()
                        .map(str::to_owned)
                        .ok_or("userConfig choices must be strings")
                })
                .collect::<Result<Vec<_>, _>>()?,
            Some(_) => return Err("userConfig options must be an array of strings"),
        };
        let default = object.get("default").cloned();
        let min = object.get("min").and_then(Value::as_f64);
        let max = object.get("max").and_then(Value::as_f64);
        let option = Self {
            kind,
            title,
            description,
            required,
            sensitive,
            multiple,
            options,
            default,
            min,
            max,
        };
        if !option.valid() {
            return Err("userConfig option schema is invalid");
        }
        Ok(option)
    }

    pub(super) fn valid(&self) -> bool {
        bounded_label(&self.title, 256)
            && self.description.chars().count() <= 2048
            && !self.description.chars().any(char::is_control)
            && (!self.multiple || self.kind == Kind::String)
            && (self.min.is_none() && self.max.is_none() || self.kind == Kind::Number)
            && self.min.zip(self.max).is_none_or(|(min, max)| min <= max)
            && (self.options.is_empty()
                || (self.kind == Kind::String
                    && !self.multiple
                    && !self.sensitive
                    && self.options.len() <= MAX_COMPONENT_ENTRIES
                    && self.options.iter().all(|value| bounded_label(value, 64))
                    && self.options.iter().collect::<BTreeSet<_>>().len() == self.options.len()))
            && self
                .default
                .as_ref()
                .is_none_or(|value| self.render(value).is_some())
    }

    pub(super) fn parse_env_value(&self, raw: &str) -> Option<Value> {
        match self.kind {
            Kind::String if self.multiple => {
                let items: Vec<String> = serde_json::from_str(raw).ok()?;
                Some(json!(items))
            }
            Kind::Number | Kind::Boolean => serde_json::from_str(raw.trim()).ok(),
            _ => Some(Value::String(raw.to_owned())),
        }
    }

    pub(super) fn render(&self, value: &Value) -> Option<String> {
        match self.kind {
            Kind::String if self.multiple => {
                let items = value.as_array()?;
                if (self.required && items.is_empty())
                    || items.len() > MAX_COMPONENT_ENTRIES
                    || items
                        .iter()
                        .any(|item| item.as_str().is_none_or(|item| !option_text(item)))
                {
                    return None;
                }
                let encoded = value.to_string();
                option_text(&encoded).then_some(encoded)
            }
            Kind::String | Kind::File | Kind::Directory => {
                let value = value.as_str()?;
                (option_text(value)
                    && (!self.required || !value.is_empty())
                    && (self.options.is_empty()
                        || self.options.iter().any(|choice| choice == value)))
                .then(|| value.to_owned())
            }
            Kind::Boolean => value.as_bool().map(|value| value.to_string()),
            Kind::Number => {
                let number = value.as_f64()?;
                (number.is_finite()
                    && self.min.is_none_or(|min| min <= number)
                    && self.max.is_none_or(|max| number <= max))
                .then(|| value.to_string())
            }
        }
    }

    fn to_settings_node(&self, key: &str) -> SettingsNode {
        let mut constraints = SettingsConstraints::default();
        if self.kind == Kind::Number {
            constraints.minimum = self.min;
            constraints.maximum = self.max;
        }
        let kind = match self.kind {
            Kind::String if self.multiple => SettingsNodeKind::List {
                item: Box::new(SettingsNode {
                    id: format!("{key}_item"),
                    path: format!("/{key}/*"),
                    title: self.title.clone(),
                    description: String::new(),
                    required: true,
                    default: None,
                    constraints: SettingsConstraints::default(),
                    sensitive: self.sensitive,
                    secret: false,
                    kind: SettingsNodeKind::Text,
                }),
            },
            Kind::String if !self.options.is_empty() => SettingsNodeKind::Choice {
                options: self
                    .options
                    .iter()
                    .enumerate()
                    .map(|(index, choice)| SettingsOption {
                        id: sanitize_option_id(choice, index),
                        title: choice.clone(),
                        description: String::new(),
                        value: Value::String(choice.clone()),
                    })
                    .collect(),
            },
            Kind::String => SettingsNodeKind::Text,
            Kind::Boolean => SettingsNodeKind::Boolean,
            Kind::Number => SettingsNodeKind::Number,
            Kind::File => SettingsNodeKind::Path {
                path_kind: PathInputKind::File,
            },
            Kind::Directory => SettingsNodeKind::Path {
                path_kind: PathInputKind::Directory,
            },
        };
        let default = if self.sensitive {
            None
        } else {
            self.default.clone()
        };
        SettingsNode {
            id: key.to_owned(),
            path: format!("/{key}"),
            title: self.title.clone(),
            description: self.description.clone(),
            required: self.required,
            default,
            constraints,
            sensitive: self.sensitive,
            secret: false,
            kind,
        }
    }
}

pub(super) fn parse_manifest_user_config(
    raw: Option<&Value>,
    channels: &BTreeMap<String, super::claude_channels::Channel>,
    diagnostics: &mut Vec<String>,
) -> BTreeMap<String, UserConfigOption> {
    let mut schema = BTreeMap::new();
    if let Some(entries) = raw.and_then(Value::as_object) {
        for (key, value) in entries.iter().take(MAX_COMPONENT_ENTRIES) {
            if !valid_settings_key(key) {
                diagnostics.push(format!("Claude userConfig key {key:?} is invalid"));
                continue;
            }
            match UserConfigOption::from_manifest_entry(key, value) {
                Ok(option) => {
                    schema.insert(key.clone(), option);
                }
                Err(error) => {
                    diagnostics.push(format!("Claude userConfig.{key}: {error}"));
                }
            }
        }
    }
    for channel in channels.values() {
        for (key, option) in channel.user_config_options() {
            if valid_settings_key(&key) {
                schema.entry(key).or_insert(option);
            }
        }
    }
    schema
}

pub(super) fn build_settings_contract(
    plugin_title: &str,
    schema: &BTreeMap<String, UserConfigOption>,
) -> Option<SettingsContract> {
    if schema.is_empty() {
        return None;
    }
    let mut root = SettingsNode::root_object(
        format!("{plugin_title} configuration"),
        "Plugin user configuration options. Sensitive options are stored encrypted in the host secret store.",
    );
    let fields = schema
        .iter()
        .map(|(key, option)| option.to_settings_node(key))
        .collect::<Vec<_>>();
    // Provide a default map only for keys that explicitly declare defaults so
    // optional/sensitive fields without defaults stay unset cleanly.
    let mut defaults = Map::new();
    for field in &fields {
        if let Some(default) = &field.default {
            defaults.insert(field.id.clone(), default.clone());
        }
    }
    root.default = Some(Value::Object(defaults));
    root.kind = SettingsNodeKind::Object { fields };
    let contract = SettingsContract::new(root);
    contract.validate().ok()?;
    Some(contract)
}

pub(super) fn resolve_user_config(
    plugin_key: Option<&PluginKey>,
    schema: &BTreeMap<String, UserConfigOption>,
    raw_user_config: Option<&Value>,
    persisted_settings: &Value,
    user_config_env: &BTreeMap<String, String>,
    diagnostics: &mut Vec<String>,
) -> ResolvedUserConfig {
    let mut resolved = ResolvedUserConfig::default();
    mcp::add_user_defaults(raw_user_config, &mut resolved.defaults_rendered);
    for (key, option) in schema {
        if !option.sensitive
            && let Some(default) = option.default.as_ref()
            && let Some(rendered) = option.render(default)
        {
            resolved.defaults_rendered.insert(key.clone(), rendered);
            resolved.typed.insert(key.clone(), default.clone());
        }
    }
    resolved
        .prompt_options
        .clone_from(&resolved.defaults_rendered);

    let secret_store = plugin_key.map(|_| FileSecretStore::new(PLUGIN_SECRETS_NAMESPACE));
    let persisted_map = persisted_settings.as_object();

    let mut keys = BTreeSet::new();
    keys.extend(schema.keys().cloned());
    if let Some(raw) = raw_user_config.and_then(Value::as_object) {
        keys.extend(raw.keys().cloned());
    }
    keys.extend(user_config_env.keys().cloned());
    if let Some(map) = persisted_map {
        keys.extend(map.keys().cloned());
    }

    for key in keys {
        let option = schema.get(&key);
        let raw_def = raw_user_config
            .and_then(Value::as_object)
            .and_then(|map| map.get(&key));
        let is_sensitive = option.is_some_and(|opt| opt.sensitive)
            || raw_def.is_some_and(|def| def["sensitive"] == true);

        // 1. Persisted encrypted secret or non-sensitive plugin setting.
        let persisted_value: Option<Value> = if is_sensitive {
            let stored = plugin_key.zip(secret_store.as_ref()).and_then(|(pk, store)| {
                let secret_name = plugin_settings_secret_name(&key);
                let full_key = plugin_secret_full_key(pk, &secret_name);
                match store.get_secret(&full_key) {
                    Ok(Some(raw)) if !raw.is_empty() => {
                        Some(serde_json::from_str::<Value>(&raw).unwrap_or(Value::String(raw)))
                    }
                    Ok(_) => None,
                    Err(error) => {
                        diagnostics.push(format!(
                            "Claude userConfig.{key}: failed to read secret store: {error}"
                        ));
                        None
                    }
                }
            });
            stored.or_else(|| {
                // Fall back to non-sentinel inline setting if present.
                persisted_map
                    .and_then(|map| map.get(&key))
                    .filter(|val| !is_sentinel_value(val))
                    .cloned()
            })
        } else {
            persisted_map
                .and_then(|map| map.get(&key))
                .filter(|val| !val.is_null())
                .cloned()
        };

        if let Some(value) = persisted_value {
            let rendered = option
                .and_then(|opt| opt.render(&value))
                .or_else(|| render_untyped(&value));
            if let Some(rendered) = rendered {
                resolved.persisted_rendered.insert(key.clone(), rendered.clone());
                resolved.typed.insert(key.clone(), value);
                if is_sensitive {
                    if !rendered.is_empty() {
                        resolved.sensitive_values.push(rendered);
                    }
                    resolved
                        .prompt_options
                        .insert(key.clone(), "[redacted]".into());
                } else {
                    resolved.prompt_options.insert(key.clone(), rendered);
                }
                continue;
            } else {
                diagnostics.push(format!(
                    "Claude userConfig.{key}: persisted setting does not match its declared type"
                ));
            }
        }

        // 2. Ambient environment mapping via `--option-env`.
        if let Some(variable) = user_config_env.get(&key) {
            if let Ok(raw) = mcp::read_var(variable) {
                let parsed = if let Some(opt) = option {
                    opt.parse_env_value(&raw)
                } else {
                    parse_raw_def_env(raw_def, &raw)
                };
                if let Some(typed) = parsed {
                    let rendered = option
                        .and_then(|opt| opt.render(&typed))
                        .unwrap_or_else(|| raw.clone());
                    resolved.typed.insert(key.clone(), typed);
                    if is_sensitive {
                        if !rendered.is_empty() {
                            resolved.sensitive_values.push(rendered);
                        }
                        resolved
                            .prompt_options
                            .insert(key.clone(), "[redacted]".into());
                    } else {
                        resolved.prompt_options.insert(key.clone(), rendered);
                    }
                    continue;
                } else {
                    diagnostics.push(format!(
                        "Claude option {key:?} could not be parsed from {variable}"
                    ));
                }
            }
        }

        // 3. Sensitive keys without value still redact in prompt context.
        if is_sensitive {
            resolved
                .prompt_options
                .insert(key.clone(), "[redacted]".into());
        }
    }

    resolved.sensitive_values.sort();
    resolved.sensitive_values.dedup();
    resolved
}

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

/// Hydrate encrypted sensitive settings (and optional `user_config_env` mappings)
/// into a transient settings copy before contract validation at plugin load time.
/// The returned value is never persisted or returned to callers.
pub(crate) fn hydrate_settings_for_validation(
    plugin_key: &PluginKey,
    contract: &SettingsContract,
    persisted: &Value,
    user_config_env: Option<&BTreeMap<String, String>>,
) -> Value {
    let mut sensitive_nodes = Vec::new();
    collect_sensitive_settings_nodes(&contract.root, &mut sensitive_nodes);
    let mut hydrated = persisted.clone();
    if sensitive_nodes.is_empty() && user_config_env.is_none_or(BTreeMap::is_empty) {
        return hydrated;
    }
    if !sensitive_nodes.is_empty() {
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
    }
    if let Some(env_map) = user_config_env {
        let mut all_nodes = Vec::new();
        collect_leaf_settings_nodes(&contract.root, &mut all_nodes);
        for node in all_nodes {
            if get_json_path(&hydrated, &node.path).is_some_and(|value| !value.is_null()) {
                continue;
            }
            let key = node.path.trim_start_matches('/');
            if let Some(variable) = env_map.get(key)
                && let Ok(raw) = mcp::read_var(variable)
            {
                let parsed = parse_node_env_value(node, &raw);
                set_json_path(&mut hydrated, &node.path, parsed);
            }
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

fn collect_leaf_settings_nodes<'a>(node: &'a SettingsNode, out: &mut Vec<&'a SettingsNode>) {
    match &node.kind {
        SettingsNodeKind::Object { fields } => {
            for field in fields {
                collect_leaf_settings_nodes(field, out);
            }
        }
        _ if !node.path.is_empty() => out.push(node),
        _ => {}
    }
}

fn parse_node_env_value(node: &SettingsNode, raw: &str) -> Value {
    match &node.kind {
        SettingsNodeKind::Boolean => raw
            .trim()
            .parse::<bool>()
            .map(Value::Bool)
            .unwrap_or_else(|_| Value::String(raw.to_owned())),
        SettingsNodeKind::Integer => raw
            .trim()
            .parse::<i64>()
            .map(|value| Value::Number(value.into()))
            .unwrap_or_else(|_| Value::String(raw.to_owned())),
        SettingsNodeKind::Number => raw
            .trim()
            .parse::<serde_json::Number>()
            .map(Value::Number)
            .unwrap_or_else(|_| Value::String(raw.to_owned())),
        SettingsNodeKind::List { .. } => {
            serde_json::from_str::<Value>(raw).unwrap_or_else(|_| json!([raw]))
        }
        _ => Value::String(raw.to_owned()),
    }
}

fn get_json_path<'a>(root: &'a Value, path: &str) -> Option<&'a Value> {
    let mut cursor = root;
    for segment in path.trim().trim_start_matches('/').split('/').filter(|s| !s.is_empty()) {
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

fn parse_raw_def_env(definition: Option<&Value>, raw: &str) -> Option<Value> {
    let Some(definition) = definition else {
        return Some(Value::String(raw.to_owned()));
    };
    if definition["multiple"] == true {
        let values: Vec<String> = serde_json::from_str(raw).ok()?;
        return Some(json!(values));
    }
    match definition["type"].as_str() {
        Some("boolean") => raw.trim().parse::<bool>().ok().map(Value::Bool),
        Some("number") => raw
            .trim()
            .parse::<serde_json::Number>()
            .ok()
            .map(Value::Number),
        _ => Some(Value::String(raw.to_owned())),
    }
}

fn render_untyped(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => option_text(text).then(|| text.clone()),
        Value::Bool(flag) => Some(flag.to_string()),
        Value::Number(num) => Some(num.to_string()),
        Value::Array(items) if items.iter().all(Value::is_string) => {
            let encoded = value.to_string();
            option_text(&encoded).then_some(encoded)
        }
        _ => None,
    }
}

fn valid_settings_key(key: &str) -> bool {
    !key.is_empty()
        && key.len() <= 64
        && key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

fn sanitize_option_id(choice: &str, index: usize) -> String {
    let mut id: String = choice
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .take(48)
        .collect();
    if id.is_empty() {
        id = format!("option_{index}");
    }
    id
}

fn bounded_label(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.chars().count() <= max && !value.chars().any(char::is_control)
}

fn option_text(value: &str) -> bool {
    value.len() <= 64 * 1024 && !value.contains('\0')
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_valid_settings_contract_and_resolves_precedence() {
        let manifest = json!({
            "userConfig": {
                "api_key": {
                    "type": "string",
                    "title": "API Key",
                    "description": "Secret credential",
                    "sensitive": true,
                    "required": true
                },
                "region": {
                    "type": "string",
                    "title": "Region",
                    "options": ["us", "eu"],
                    "default": "us"
                },
                "retries": {
                    "type": "number",
                    "title": "Retries",
                    "min": 0,
                    "max": 10,
                    "default": 3
                },
                "tags": {
                    "type": "string",
                    "title": "Tags",
                    "multiple": true,
                    "default": ["prod"]
                }
            }
        });
        let mut diagnostics = Vec::new();
        let schema = parse_manifest_user_config(
            manifest.get("userConfig"),
            &BTreeMap::new(),
            &mut diagnostics,
        );
        assert!(diagnostics.is_empty(), "{diagnostics:?}");
        let contract = build_settings_contract("Fixture", &schema).expect("settings contract");
        contract.validate().expect("valid settings contract");
        assert!(contract.validate_value(&json!({
            "api_key": "sk-live-123",
            "region": "eu",
            "retries": 5,
            "tags": ["a", "b"]
        })).is_ok());
        assert!(contract.validate_value(&json!({
            "api_key": "sk-live-123",
            "region": "invalid-region"
        })).is_err());

        let resolved = resolve_user_config(
            None,
            &schema,
            manifest.get("userConfig"),
            &json!({"region": "eu", "retries": 7}),
            &BTreeMap::new(),
            &mut diagnostics,
        );
        assert_eq!(resolved.persisted_rendered.get("region").map(String::as_str), Some("eu"));
        assert_eq!(resolved.persisted_rendered.get("retries").map(String::as_str), Some("7"));
        assert_eq!(resolved.prompt_options.get("region").map(String::as_str), Some("eu"));
        assert_eq!(resolved.prompt_options.get("api_key").map(String::as_str), Some("[redacted]"));
    }
}
