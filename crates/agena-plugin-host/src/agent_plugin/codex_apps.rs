//! Parse structured Codex app connector metadata from `.app.json` and manifest `apps`.

use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use url::Url;

use super::{AgentPluginFormat, MAX_MANIFEST_BYTES, Manifest, package_path, read_package_bytes};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodexAppConnector {
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mcp_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auth_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub scopes: Vec<String>,
    pub source: String,
}

pub(super) fn discover(
    root: &Path,
    format: AgentPluginFormat,
    manifest: &Manifest,
    watch_paths: &mut BTreeSet<PathBuf>,
    diagnostics: &mut Vec<String>,
) -> Vec<CodexAppConnector> {
    if !matches!(
        format,
        AgentPluginFormat::AgentPluginsV1 | AgentPluginFormat::Codex
    ) {
        return Vec::new();
    }
    let mut discovered = BTreeMap::<String, CodexAppConnector>::new();

    if let Ok(app_json) = package_path(root, Path::new(".app.json")) {
        watch_paths.insert(app_json.clone());
        if app_json.exists() {
            parse_app_file(root, &app_json, ".app.json", &mut discovered, diagnostics);
        }
    }

    let openai = match format {
        AgentPluginFormat::AgentPluginsV1 => manifest
            .document
            .get("extensions")
            .and_then(|extensions| extensions.get("com.openai"))
            .and_then(Value::as_object)
            .or(manifest.codex_overlay.as_ref()),
        AgentPluginFormat::Codex => Some(&manifest.document),
        _ => None,
    };

    if let Some(apps_value) = openai.and_then(|ext| ext.get("apps")) {
        parse_apps_value(
            root,
            apps_value,
            "manifest.apps",
            watch_paths,
            &mut discovered,
            diagnostics,
        );
    }

    discovered.into_values().collect()
}

fn parse_app_file(
    root: &Path,
    path: &Path,
    source: &str,
    discovered: &mut BTreeMap<String, CodexAppConnector>,
    diagnostics: &mut Vec<String>,
) {
    let relative = path.strip_prefix(root).unwrap_or(path);
    let bytes = match read_package_bytes(root, relative, MAX_MANIFEST_BYTES) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return,
        Err(error) => {
            diagnostics.push(format!("{source}: {error}"));
            return;
        }
    };
    let document: Value = match serde_json::from_slice(&bytes) {
        Ok(value) => value,
        Err(error) => {
            diagnostics.push(format!("{source}: invalid JSON: {error}"));
            return;
        }
    };
    let mut ignored = BTreeSet::new();
    parse_apps_value(root, &document, source, &mut ignored, discovered, diagnostics);
}

fn parse_apps_value(
    root: &Path,
    value: &Value,
    source: &str,
    watch_paths: &mut BTreeSet<PathBuf>,
    discovered: &mut BTreeMap<String, CodexAppConnector>,
    diagnostics: &mut Vec<String>,
) {
    match value {
        Value::String(relative) => {
            let trimmed = relative.trim();
            if trimmed.is_empty() {
                return;
            }
            if trimmed.ends_with(".json") || trimmed.contains('/') || trimmed.starts_with('.') {
                match package_path(root, Path::new(trimmed)) {
                    Ok(path) => {
                        watch_paths.insert(path.clone());
                        if path.exists() {
                            parse_app_file(root, &path, trimmed, discovered, diagnostics);
                        } else {
                            diagnostics.push(format!("{source}: referenced file {trimmed:?} does not exist"));
                        }
                    }
                    Err(error) => diagnostics.push(format!("{source}: {error}")),
                }
            } else {
                insert_connector(
                    discovered,
                    CodexAppConnector {
                        id: trimmed.to_owned(),
                        name: None,
                        description: None,
                        mcp_url: None,
                        auth_mode: None,
                        scopes: Vec::new(),
                        source: source.to_owned(),
                    },
                );
            }
        }
        Value::Array(items) => {
            for (index, item) in items.iter().enumerate() {
                let item_source = format!("{source}[{index}]");
                match item {
                    Value::String(id) => {
                        let id = id.trim();
                        if !id.is_empty() {
                            insert_connector(
                                discovered,
                                CodexAppConnector {
                                    id: id.to_owned(),
                                    name: None,
                                    description: None,
                                    mcp_url: None,
                                    auth_mode: None,
                                    scopes: Vec::new(),
                                    source: item_source,
                                },
                            );
                        }
                    }
                    Value::Object(map) => {
                        if let Some(connector) = parse_connector_object(None, map, &item_source, diagnostics) {
                            insert_connector(discovered, connector);
                        }
                    }
                    _ => diagnostics.push(format!("{item_source}: expected app object or identifier")),
                }
            }
        }
        Value::Object(map) => {
            if let Some(list) = map.get("apps").or_else(|| map.get("connectors")) {
                parse_apps_value(root, list, source, watch_paths, discovered, diagnostics);
                return;
            }
            if looks_like_single_connector(map) {
                if let Some(connector) = parse_connector_object(None, map, source, diagnostics) {
                    insert_connector(discovered, connector);
                }
                return;
            }
            for (key, entry) in map {
                let entry_source = format!("{source}.{key}");
                match entry {
                    Value::Object(obj) => {
                        if let Some(connector) =
                            parse_connector_object(Some(key), obj, &entry_source, diagnostics)
                        {
                            insert_connector(discovered, connector);
                        }
                    }
                    Value::String(url_or_name) => {
                        let mcp_url = validate_mcp_url(url_or_name).ok();
                        insert_connector(
                            discovered,
                            CodexAppConnector {
                                id: key.clone(),
                                name: mcp_url.is_none().then(|| url_or_name.clone()),
                                description: None,
                                mcp_url,
                                auth_mode: None,
                                scopes: Vec::new(),
                                source: entry_source,
                            },
                        );
                    }
                    _ => diagnostics.push(format!("{entry_source}: expected connector object")),
                }
            }
        }
        _ => diagnostics.push(format!("{source}: expected string, array, or object")),
    }
}

fn looks_like_single_connector(map: &Map<String, Value>) -> bool {
    map.contains_key("id")
        || map.contains_key("appId")
        || map.contains_key("connectorId")
        || map.contains_key("mcpUrl")
        || map.contains_key("mcp_url")
        || map.contains_key("url")
}

fn parse_connector_object(
    fallback_id: Option<&str>,
    map: &Map<String, Value>,
    source: &str,
    diagnostics: &mut Vec<String>,
) -> Option<CodexAppConnector> {
    let id = string_field(map, &["id", "appId", "connectorId", "slug", "name"])
        .or_else(|| fallback_id.map(str::to_owned))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let Some(id) = id else {
        diagnostics.push(format!("{source}: Codex app connector is missing an id"));
        return None;
    };
    let name = string_field(map, &["name", "displayName", "title"]);
    let description = string_field(map, &["description", "summary"]);
    let raw_mcp_url = string_field(map, &["mcpUrl", "mcp_url", "endpoint", "url"]);
    let mcp_url = match raw_mcp_url {
        Some(raw) => match validate_mcp_url(&raw) {
            Ok(valid) => Some(valid),
            Err(error) => {
                diagnostics.push(format!("{source}: {error}"));
                None
            }
        },
        None => None,
    };
    let auth_mode = string_field(map, &["authMode", "auth_mode", "authType", "auth_type"])
        .or_else(|| {
            map.get("auth")
                .and_then(Value::as_object)
                .and_then(|auth| string_field(auth, &["type", "mode"]))
        })
        .or_else(|| {
            map.get("auth")
                .and_then(Value::as_str)
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
        });
    let scopes = map
        .get("scopes")
        .or_else(|| {
            map.get("auth")
                .and_then(Value::as_object)
                .and_then(|auth| auth.get("scopes"))
        })
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(Value::as_str)
                .map(str::trim)
                .filter(|scope| !scope.is_empty())
                .map(str::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();

    Some(CodexAppConnector {
        id,
        name,
        description,
        mcp_url,
        auth_mode,
        scopes,
        source: source.to_owned(),
    })
}

fn string_field(map: &Map<String, Value>, keys: &[&str]) -> Option<String> {
    keys.iter()
        .find_map(|key| map.get(*key).and_then(Value::as_str))
        .map(|value| value.trim().to_owned())
        .filter(|value| !value.is_empty())
}

fn validate_mcp_url(raw: &str) -> Result<String, String> {
    if raw.chars().any(char::is_control) {
        return Err("MCP URL must not contain control characters".into());
    }
    let parsed = Url::parse(raw).map_err(|_| format!("invalid MCP URL {raw:?}"))?;
    if !matches!(parsed.scheme(), "http" | "https")
        || parsed.host().is_none()
        || !parsed.username().is_empty()
        || parsed.password().is_some()
    {
        return Err(format!(
            "MCP URL {raw:?} must be an HTTP(S) URL without embedded credentials"
        ));
    }
    Ok(parsed.to_string())
}

fn insert_connector(
    discovered: &mut BTreeMap<String, CodexAppConnector>,
    connector: CodexAppConnector,
) {
    discovered.entry(connector.id.clone()).or_insert(connector);
}
