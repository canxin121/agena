//! Adapt tool contracts (help text and input schemas) to the active session
//! kind (Project vs. Global/Bot), host platform, and shell execution mode.

use serde_json::Value;

use super::{RegisteredTool, ToolExecutor};

const MODE_PREFIX: &str = "Execution resource mode: ";

impl ToolExecutor {
    pub(super) fn with_resource_mode_help(&self, tool: &RegisteredTool) -> RegisteredTool {
        let ns = tool.namespace();
        let plugin = tool.plugin_name();
        let name = tool.tool_name();

        let is_shell_exec_tool = matches!(
            (ns, plugin, name),
            (
                "agena",
                "shell",
                "exec" | "spawn" | "watch" | "open" | "write"
            )
        );
        let is_session_shaped_tool = matches!((ns, plugin), ("agena", "fs" | "shell" | "lsp"))
            || matches!((ns, plugin, name), ("agena", "agent" | "team", "spawn"))
            || matches!((ns, plugin, name), ("agena", "memory", "write"))
            || matches!(
                (ns, plugin, name),
                ("agena", "browser", "create_context" | "screenshot" | "upload")
            )
            || matches!((ns, plugin, name), ("agena", "session", "executables"))
            || matches!((ns, plugin, name), ("agena", "skills", "list"));

        if !is_shell_exec_tool && !is_session_shaped_tool {
            return tool.clone();
        }

        let mut definition = tool.definition().clone();
        let mut changed = false;

        if is_session_shaped_tool {
            changed |= shape_schema_for_session(
                ns,
                plugin,
                name,
                self.is_global(),
                &mut definition.contract.input_schema,
            );
            changed |= shape_help_for_session(
                ns,
                plugin,
                name,
                self.is_global(),
                &mut definition.docs.help,
            );
        }

        if is_shell_exec_tool {
            let mode = if self.sandbox_enabled() {
                "MXC is enabled. The sandbox enforces configured path and network permissions, including authority ceilings."
            } else if self.resource_guard_enabled() {
                "MXC is disabled and resource_guard is enabled. Declare actual reads, writes and network effects before direct execution."
            } else {
                "MXC and resource_guard are disabled. Tool and command approval rules still apply."
            };

            let current = definition.docs.help.as_deref();
            let cleaned = strip_dual_mode_shell_help(current);
            let help = mode_help(cleaned.as_deref(), mode);
            if current != Some(help.as_str()) {
                definition.docs.help = Some(help);
                changed = true;
            }

            if !self.resource_guard_enabled() {
                for field in ["reads", "writes", "network"] {
                    changed |= remove_schema_property(&mut definition.contract.input_schema, field);
                }
            }

            #[cfg(not(windows))]
            {
                changed |= remove_enum_variant(
                    &mut definition.contract.input_schema,
                    "shell",
                    "powershell",
                );
            }
        }

        if !changed {
            return tool.clone();
        }
        tool.with_definition(definition)
            .unwrap_or_else(|_| tool.clone())
    }
}

/// Shapes a tool's JSON Schema for either a Project session (`is_global == false`)
/// or a Global/Bot session (`is_global == true`), so parameters and enum values
/// that belong only to the other session kind do not coexist in the same contract.
fn shape_schema_for_session(
    ns: &str,
    plugin: &str,
    name: &str,
    is_global: bool,
    schema: &mut Value,
) -> bool {
    let mut changed = false;

    if matches!((ns, plugin), ("agena", "fs" | "shell" | "lsp")) {
        if is_global {
            let folder_desc = match (plugin, name) {
                ("shell", _) => "Absolute base folder when workdir is omitted.",
                ("fs", "apply_patch") => "Absolute base folder for relative patch paths.",
                _ => "Absolute base folder for relative paths.",
            };
            changed |= set_property_description(schema, "folder", folder_desc);
            changed |= rewrite_property_descriptions(schema, |key, desc| match key {
                "path" | "file_path" | "file_paths" | "paths" => {
                    let adapted = desc
                        .replace(
                            "Relative paths are resolved from the\nworkspace root.",
                            "Absolute path, or relative to `folder`.",
                        )
                        .replace(
                            "Relative paths are resolved from the workspace root.",
                            "Absolute path, or relative to `folder`.",
                        )
                        .replace(
                            "Relative paths resolve from the\nworkspace root.",
                            "Absolute path, or relative to `folder`.",
                        )
                        .replace(
                            "Relative paths resolve from the workspace root.",
                            "Absolute path, or relative to `folder`.",
                        )
                        .replace(
                            "Defaults to the workspace root.",
                            "Absolute path, or relative to `folder`.",
                        )
                        .replace(
                            "Path to a file or directory inside the workspace.",
                            "Absolute path, or relative to `folder`.",
                        );
                    (adapted != desc).then_some(adapted)
                }
                "workdir" => {
                    Some("Absolute working directory, or relative to `folder`.".to_owned())
                }
                _ => None,
            });
        } else {
            changed |= remove_schema_property(schema, "folder");
            changed |= rewrite_property_descriptions(schema, |key, desc| match key {
                "workdir" => Some("Working directory relative to the project root, or absolute.".to_owned()),
                "path" | "file_path" | "file_paths" | "paths" => {
                    let cleaned = desc
                        .replace(" (relative to workspace root or `folder`)", "")
                        .replace(" or `folder`", "");
                    (cleaned != desc).then_some(cleaned)
                }
                _ => None,
            });
        }
    }

    if is_global && matches!((ns, plugin, name), ("agena", "agent" | "team", "spawn")) {
        changed |= remove_schema_property(schema, "isolation");
    }

    if matches!((ns, plugin, name), ("agena", "memory", "write")) {
        if is_global {
            changed |= remove_enum_variant(schema, "scope", "workspace");
            changed |= set_property_description(
                schema,
                "scope",
                "Global Bot memory (default) or a checkpoint for the invoking session only.",
            );
        } else {
            changed |= remove_enum_variant(schema, "scope", "global");
            changed |= set_property_description(
                schema,
                "scope",
                "Workspace knowledge (default) or a checkpoint for the invoking session only.",
            );
        }
    }

    if matches!((ns, plugin, name), ("agena", "browser", "create_context")) {
        if is_global {
            changed |= remove_enum_variant(schema, "scope", "workspace");
        } else {
            changed |= remove_enum_variant(schema, "scope", "bot");
        }
    }

    if matches!((ns, plugin, name), ("agena", "browser", "screenshot")) {
        let desc = if is_global {
            "Optional absolute PNG output path. Defaults to session artifacts."
        } else {
            "Optional workspace-relative or absolute PNG output path. Defaults to workspace artifacts."
        };
        changed |= set_property_description(schema, "path", desc);
    }

    if is_global && matches!((ns, plugin, name), ("agena", "browser", "upload")) {
        changed |= set_property_description(
            schema,
            "files",
            "Absolute file paths, including local attachment paths.",
        );
    }

    if is_global && matches!((ns, plugin, name), ("agena", "session", "executables")) {
        changed |= remove_schema_property(schema, "probe_versions");
    }

    if is_global && matches!((ns, plugin, name), ("agena", "skills", "list")) {
        changed |= remove_schema_property(schema, "scope");
    }

    changed
}

fn shape_help_for_session(
    ns: &str,
    plugin: &str,
    name: &str,
    is_global: bool,
    help: &mut Option<String>,
) -> bool {
    if is_global
        && matches!((ns, plugin, name), ("agena", "session", "executables"))
        && let Some(current) = help.as_deref()
    {
        let cleaned = current
            .replace(
                " probe_versions runs bounded version commands only when 1–8 names are supplied.",
                "",
            )
            .replace(
                "probe_versions runs bounded version commands only when 1–8 names are supplied. ",
                "",
            );
        if cleaned != current {
            *help = Some(cleaned);
            return true;
        }
    }
    false
}

/// Strips static dual-mode MXC/resource_guard boilerplate from shell tool help
/// because the dynamic `Execution resource mode:` header states the exact mode.
fn strip_dual_mode_shell_help(help: Option<&str>) -> Option<String> {
    let raw = help?;
    let mut text = raw.to_owned();
    for snippet in [
        " With MXC enabled, omit reads/writes/network: configured path and network permissions define the sandbox. With MXC off and resource_guard enabled, declare actual resources; the resource guard checks them and prompts for missing declarations.",
        " With MXC enabled, omit reads/writes/network; configured permissions apply. Resource declarations are checked only when MXC is off and resource_guard is enabled.",
        " With MXC enabled, omit resource declarations for both launch and later input; configured permissions are captured at startup. Reopen the terminal after its sandbox mode or permissions change. With MXC off, resource_guard controls both resource declaration checks and prompts for missing declarations.",
        " Omit reads/writes/network for MXC; the terminal retains its startup sandbox policy. With MXC off and resource_guard enabled, declare resources used by the entered operation.",
    ] {
        text = text.replace(snippet, "");
    }
    Some(text)
}

fn remove_schema_property(schema: &mut Value, field: &str) -> bool {
    let Some(obj) = schema.as_object_mut() else {
        return false;
    };
    let mut changed = false;

    if let Some(props) = obj.get_mut("properties").and_then(Value::as_object_mut)
        && props.remove(field).is_some()
    {
        changed = true;
    }
    if let Some(req) = obj.get_mut("required").and_then(Value::as_array_mut) {
        let before = req.len();
        req.retain(|v| v.as_str() != Some(field));
        if req.len() != before {
            changed = true;
        }
    }
    for key in ["oneOf", "anyOf", "allOf"] {
        if let Some(variants) = obj.get_mut(key).and_then(Value::as_array_mut) {
            for variant in variants {
                changed |= remove_schema_property(variant, field);
            }
        }
    }
    changed
}

/// Removes one string enum variant from a property's inline schema and any
/// referenced `#/$defs/<Name>` definition.
fn remove_enum_variant(schema: &mut Value, field: &str, variant: &str) -> bool {
    let mut def_names = Vec::new();
    let mut changed = false;

    if let Some(prop) = schema
        .get_mut("properties")
        .and_then(Value::as_object_mut)
        .and_then(|props| props.get_mut(field))
    {
        collect_def_refs(prop, &mut def_names);
        changed |= strip_variant_from_node(prop, variant);
    }

    if let Some(defs) = schema.get_mut("$defs").and_then(Value::as_object_mut) {
        for def_name in def_names {
            if let Some(def) = defs.get_mut(&def_name) {
                changed |= strip_variant_from_node(def, variant);
            }
        }
    }

    if let Some(obj) = schema.as_object_mut() {
        for key in ["oneOf", "anyOf", "allOf"] {
            if let Some(variants) = obj.get_mut(key).and_then(Value::as_array_mut) {
                for branch in variants {
                    changed |= remove_enum_variant(branch, field, variant);
                }
            }
        }
    }

    changed
}

fn collect_def_refs(node: &Value, out: &mut Vec<String>) {
    let Some(obj) = node.as_object() else {
        return;
    };
    if let Some(r) = obj.get("$ref").and_then(Value::as_str)
        && let Some(name) = r.strip_prefix("#/$defs/")
        && !out.iter().any(|existing| existing == name)
    {
        out.push(name.to_owned());
    }
    for key in ["oneOf", "anyOf", "allOf"] {
        if let Some(arr) = obj.get(key).and_then(Value::as_array) {
            for item in arr {
                collect_def_refs(item, out);
            }
        }
    }
}

fn strip_variant_from_node(node: &mut Value, variant: &str) -> bool {
    let Some(obj) = node.as_object_mut() else {
        return false;
    };
    let mut changed = false;

    if let Some(arr) = obj.get_mut("enum").and_then(Value::as_array_mut) {
        let before = arr.len();
        arr.retain(|v| v.as_str() != Some(variant));
        if arr.len() != before {
            changed = true;
        }
    }
    for key in ["oneOf", "anyOf"] {
        if let Some(arr) = obj.get_mut(key).and_then(Value::as_array_mut) {
            let before = arr.len();
            arr.retain(|item| item.get("const").and_then(Value::as_str) != Some(variant));
            if arr.len() != before {
                changed = true;
            }
            for item in arr.iter_mut() {
                changed |= strip_variant_from_node(item, variant);
            }
            arr.retain(|item| {
                item.get("enum")
                    .and_then(Value::as_array)
                    .is_none_or(|e| !e.is_empty())
            });
        }
    }

    changed
}

fn set_property_description(schema: &mut Value, field: &str, new_desc: &str) -> bool {
    let Some(obj) = schema.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    if let Some(prop) = obj
        .get_mut("properties")
        .and_then(Value::as_object_mut)
        .and_then(|props| props.get_mut(field))
        .and_then(Value::as_object_mut)
        && prop.get("description").and_then(Value::as_str) != Some(new_desc)
    {
        prop.insert("description".to_owned(), Value::String(new_desc.to_owned()));
        changed = true;
    }
    for key in ["oneOf", "anyOf", "allOf"] {
        if let Some(variants) = obj.get_mut(key).and_then(Value::as_array_mut) {
            for variant in variants {
                changed |= set_property_description(variant, field, new_desc);
            }
        }
    }
    changed
}

fn rewrite_property_descriptions<F>(schema: &mut Value, f: F) -> bool
where
    F: Fn(&str, &str) -> Option<String> + Copy,
{
    let Some(obj) = schema.as_object_mut() else {
        return false;
    };
    let mut changed = false;
    if let Some(props) = obj.get_mut("properties").and_then(Value::as_object_mut) {
        for (key, prop_val) in props.iter_mut() {
            if let Some(prop) = prop_val.as_object_mut()
                && let Some(desc) = prop.get("description").and_then(Value::as_str)
                && let Some(updated) = f(key, desc)
                && updated != desc
            {
                prop.insert("description".to_owned(), Value::String(updated));
                changed = true;
            }
        }
    }
    for key in ["oneOf", "anyOf", "allOf"] {
        if let Some(variants) = obj.get_mut(key).and_then(Value::as_array_mut) {
            for variant in variants {
                changed |= rewrite_property_descriptions(variant, f);
            }
        }
    }
    changed
}

fn mode_help(help: Option<&str>, mode: &str) -> String {
    let help = help.unwrap_or_default();
    // A trusted invocation can select a different mode after the session
    // catalog was captured. Replace its previous notice instead of retaining
    // stale advice or adding another copy on each catalog read.
    let help = if help.starts_with(MODE_PREFIX) {
        help.split_once("\n\n").map_or("", |(_, help)| help)
    } else {
        help
    };
    if help.is_empty() {
        format!("{MODE_PREFIX}{mode}")
    } else {
        format!("{MODE_PREFIX}{mode}\n\n{help}")
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn changing_invocation_mode_replaces_cached_advice_and_preserves_tool_help() {
        let isolated = mode_help(Some("Keep exact terminal input."), "MXC is enabled.");
        let direct = mode_help(Some(&isolated), "MXC is disabled.");
        assert_eq!(
            direct,
            "Execution resource mode: MXC is disabled.\n\nKeep exact terminal input."
        );
        assert_eq!(mode_help(Some(&direct), "MXC is disabled."), direct);
    }

    #[test]
    fn project_session_removes_bot_only_folder_and_keeps_isolation() {
        let mut fs_schema = json!({
            "type": "object",
            "required": ["pattern"],
            "properties": {
                "pattern": {"type": "string"},
                "path": {"type": "string", "description": "Optional base path. Defaults to the workspace root."},
                "folder": {"type": "string", "description": "Only global (Bot) sessions use it."}
            }
        });
        assert!(shape_schema_for_session(
            "agena",
            "fs",
            "glob",
            false,
            &mut fs_schema
        ));
        assert!(fs_schema["properties"].get("folder").is_none());
        assert_eq!(
            fs_schema["properties"]["path"]["description"],
            "Optional base path. Defaults to the workspace root."
        );

        let mut agent_schema = json!({
            "type": "object",
            "properties": {
                "prompt": {"type": "string"},
                "isolation": {"type": "string", "enum": ["shared", "worktree"]}
            }
        });
        assert!(!shape_schema_for_session(
            "agena",
            "agent",
            "spawn",
            false,
            &mut agent_schema
        ));
        assert!(agent_schema["properties"].get("isolation").is_some());
    }

    #[test]
    fn global_bot_session_adapts_folder_and_path_and_removes_worktree_isolation() {
        let mut fs_schema = json!({
            "type": "object",
            "properties": {
                "path": {"type": "string", "description": "Optional base path. Defaults to the workspace root."},
                "folder": {"type": "string", "description": "Only global (Bot) sessions use it; a project session keeps its root."}
            }
        });
        assert!(shape_schema_for_session(
            "agena",
            "fs",
            "glob",
            true,
            &mut fs_schema
        ));
        assert_eq!(
            fs_schema["properties"]["folder"]["description"],
            "Absolute base folder for relative paths."
        );
        assert_eq!(
            fs_schema["properties"]["path"]["description"],
            "Optional base path. Absolute path, or relative to `folder`."
        );

        let mut agent_schema = json!({
            "type": "object",
            "properties": {
                "prompt": {"type": "string"},
                "isolation": {"type": "string", "enum": ["shared", "worktree"]}
            }
        });
        assert!(shape_schema_for_session(
            "agena",
            "agent",
            "spawn",
            true,
            &mut agent_schema
        ));
        assert!(agent_schema["properties"].get("isolation").is_none());
    }

    #[test]
    fn non_resource_guard_mode_removes_shell_effect_declaration_fields() {
        let mut shell_schema = json!({
            "type": "object",
            "required": ["command"],
            "properties": {
                "command": {"type": "string"},
                "reads": {"type": "array"},
                "writes": {"type": "array"},
                "network": {"type": "array"}
            }
        });
        for field in ["reads", "writes", "network"] {
            assert!(remove_schema_property(&mut shell_schema, field));
        }
        assert!(shell_schema["properties"].get("command").is_some());
        assert!(shell_schema["properties"].get("reads").is_none());
        assert!(shell_schema["properties"].get("writes").is_none());
        assert!(shell_schema["properties"].get("network").is_none());
    }

    #[test]
    fn memory_write_scope_excludes_incompatible_session_variant() {
        let base = json!({
            "$defs": {
                "MemoryWriteScope": {
                    "type": "string",
                    "enum": ["workspace", "global", "session"]
                }
            },
            "type": "object",
            "properties": {
                "scope": {
                    "description": "Workspace knowledge or a checkpoint for the invoking session only.",
                    "anyOf": [{"$ref": "#/$defs/MemoryWriteScope"}, {"type": "null"}]
                }
            }
        });

        let mut project_schema = base.clone();
        assert!(shape_schema_for_session(
            "agena",
            "memory",
            "write",
            false,
            &mut project_schema
        ));
        assert_eq!(
            project_schema["$defs"]["MemoryWriteScope"]["enum"],
            json!(["workspace", "session"])
        );

        let mut bot_schema = base;
        assert!(shape_schema_for_session(
            "agena",
            "memory",
            "write",
            true,
            &mut bot_schema
        ));
        assert_eq!(
            bot_schema["$defs"]["MemoryWriteScope"]["enum"],
            json!(["global", "session"])
        );
    }

    #[test]
    fn browser_context_scope_and_paths_adapt_to_session_kind() {
        let base = json!({
            "$defs": {
                "BrowserContextScope": {
                    "type": "string",
                    "enum": ["session", "workspace", "bot", "global"]
                }
            },
            "type": "object",
            "properties": {
                "scope": {"$ref": "#/$defs/BrowserContextScope"}
            }
        });

        let mut project_ctx = base.clone();
        assert!(shape_schema_for_session(
            "agena",
            "browser",
            "create_context",
            false,
            &mut project_ctx
        ));
        assert_eq!(
            project_ctx["$defs"]["BrowserContextScope"]["enum"],
            json!(["session", "workspace", "global"])
        );

        let mut bot_ctx = base;
        assert!(shape_schema_for_session(
            "agena",
            "browser",
            "create_context",
            true,
            &mut bot_ctx
        ));
        assert_eq!(
            bot_ctx["$defs"]["BrowserContextScope"]["enum"],
            json!(["session", "bot", "global"])
        );

        let mut upload = json!({
            "type": "object",
            "properties": {
                "files": {"type": "array", "description": "Workspace-relative or absolute paths, including local attachment paths."}
            }
        });
        assert!(shape_schema_for_session(
            "agena",
            "browser",
            "upload",
            true,
            &mut upload
        ));
        assert_eq!(
            upload["properties"]["files"]["description"],
            "Absolute file paths, including local attachment paths."
        );
    }

    #[test]
    fn bot_session_removes_probe_versions_and_skills_list_scope() {
        let mut exec_schema = json!({
            "type": "object",
            "properties": {
                "names": {"type": "array"},
                "probe_versions": {"type": "boolean"},
                "refresh": {"type": "boolean"}
            }
        });
        assert!(shape_schema_for_session(
            "agena",
            "session",
            "executables",
            true,
            &mut exec_schema
        ));
        assert!(exec_schema["properties"].get("probe_versions").is_none());

        let mut exec_help = Some(
            "Omit names for installed tools. probe_versions runs bounded version commands only when 1–8 names are supplied. refresh bypasses cache.".to_owned(),
        );
        assert!(shape_help_for_session(
            "agena",
            "session",
            "executables",
            true,
            &mut exec_help
        ));
        assert_eq!(
            exec_help.as_deref(),
            Some("Omit names for installed tools. refresh bypasses cache.")
        );

        let mut skills_list = json!({
            "type": "object",
            "properties": {
                "query": {"type": "string"},
                "scope": {"$ref": "#/$defs/SkillScope"}
            }
        });
        assert!(shape_schema_for_session(
            "agena",
            "skills",
            "list",
            true,
            &mut skills_list
        ));
        assert!(skills_list["properties"].get("scope").is_none());
    }

    #[test]
    fn shell_enum_and_dual_mode_help_cleanup() {
        let mut shell_schema = json!({
            "$defs": {
                "ProcessShell": {"type": "string", "enum": ["bash", "powershell"]}
            },
            "type": "object",
            "properties": {
                "shell": {"$ref": "#/$defs/ProcessShell", "default": "bash"}
            }
        });
        assert!(remove_enum_variant(
            &mut shell_schema,
            "shell",
            "powershell"
        ));
        assert_eq!(
            shell_schema["$defs"]["ProcessShell"]["enum"],
            json!(["bash"])
        );

        let stripped = strip_dual_mode_shell_help(Some(
            "Run a command. With MXC enabled, omit reads/writes/network: configured path and network permissions define the sandbox. With MXC off and resource_guard enabled, declare actual resources; the resource guard checks them and prompts for missing declarations. timeout_ms limits lifetime.",
        ));
        assert_eq!(
            stripped.as_deref(),
            Some("Run a command. timeout_ms limits lifetime.")
        );
    }
}
