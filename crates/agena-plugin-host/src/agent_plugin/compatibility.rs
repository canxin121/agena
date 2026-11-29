use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

use agena_plugin_sdk::configuration::AgentJsRuntime;
use serde::{Deserialize, Serialize};

use super::AgentPluginDescriptor;

const NODE_ONLY_BUILTINS: &[&str] = &[
    "node:async_hooks",
    "node:cluster",
    "node:dgram",
    "node:diagnostics_channel",
    "node:dns",
    "node:http2",
    "node:inspector",
    "node:module",
    "node:net",
    "node:perf_hooks",
    "node:readline",
    "node:sqlite",
    "node:tls",
    "node:tty",
    "node:v8",
    "node:vm",
    "node:worker_threads",
    "node:zlib",
];

#[derive(Debug, Clone, Serialize)]
pub struct AgentPluginCompatibility {
    pub name: String,
    pub format: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub js_runtime: AgentJsRuntime,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub recommended_js_runtime: Option<AgentJsRuntime>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub node_runtime_reasons: Vec<String>,
    pub components: BTreeMap<&'static str, usize>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub cordis_dependencies: Vec<CordisDependency>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CordisDependency {
    pub entry: String,
    pub module: String,
    #[serde(flatten)]
    pub service: CordisService,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
pub struct CordisService {
    pub name: String,
    pub status: CordisServiceStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CordisServiceStatus {
    Available,
    OptionalUnavailable,
    Unavailable,
    UnsupportedIntercept,
}

/// Statically inspect an imported agent plugin directory for native `.node`
/// addons or Node-only built-in module imports not shimmed in embedded QuickJS.
pub fn detect_node_runtime_reasons(root: &Path) -> Vec<String> {
    let mut reasons = BTreeSet::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    let mut visited_files = 0usize;
    const MAX_SCAN_FILES: usize = 256;
    const MAX_SCAN_DEPTH: usize = 6;
    const MAX_SCAN_BYTES: u64 = 256 * 1024;

    while let Some((dir, depth)) = stack.pop() {
        if depth > MAX_SCAN_DEPTH || visited_files >= MAX_SCAN_FILES {
            continue;
        }
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            if visited_files >= MAX_SCAN_FILES {
                break;
            }
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            if file_type.is_symlink() {
                continue;
            }
            let path = entry.path();
            if file_type.is_dir() {
                let name = entry.file_name();
                if matches!(name.to_str(), Some(".git" | ".bin" | "dist-types")) {
                    continue;
                }
                stack.push((path, depth + 1));
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            visited_files += 1;
            let ext = path
                .extension()
                .and_then(|value| value.to_str())
                .unwrap_or_default();
            if ext.eq_ignore_ascii_case("node") {
                reasons.insert("contains native Node.js addon (.node)".to_owned());
                continue;
            }
            if !matches!(
                ext,
                "js" | "mjs" | "cjs" | "jsx" | "ts" | "mts" | "cts" | "tsx"
            ) {
                continue;
            }
            if entry
                .metadata()
                .map_or(true, |meta| meta.len() > MAX_SCAN_BYTES)
            {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            for builtin in NODE_ONLY_BUILTINS {
                let bare = builtin.strip_prefix("node:").unwrap_or(builtin);
                if text.contains(&format!("'{builtin}'"))
                    || text.contains(&format!("\"{builtin}\""))
                    || text.contains(&format!("require('{bare}')"))
                    || text.contains(&format!("require(\"{bare}\")"))
                    || text.contains(&format!("from '{bare}'"))
                    || text.contains(&format!("from \"{bare}\""))
                {
                    reasons.insert(format!("imports Node-only module `{builtin}`"));
                }
            }
        }
    }
    reasons.into_iter().collect()
}

impl AgentPluginDescriptor {
    pub fn compatibility(&self) -> AgentPluginCompatibility {
        let output_styles = self.roles.iter().filter(|role| role.output_style).count();
        let components = [
            ("agents", self.roles.len() - output_styles),
            ("bin directories", usize::from(self.bin_dir.is_some())),
            ("Codex apps", self.codex_apps.len()),
            ("commands", self.commands.len()),
            ("Cordis skills", self.cordis_skill_count),
            (
                "Cordis tools",
                self.deepseek_programs
                    .iter()
                    .map(|program| program.tools().len())
                    .sum(),
            ),
            ("eval suites", self.evals.len()),
            ("hooks", self.hooks.len()),
            ("language servers", self.lsp_servers.len()),
            (
                "managed MCP entries",
                self.deepseek_managed_mcp_servers.len(),
            ),
            ("MCP servers", self.mcp_servers.len()),
            ("MemVault integrations", self.memvault.len()),
            ("mod bundles", usize::from(self.mods.is_some())),
            ("monitors", self.monitors.len()),
            ("output styles", output_styles),
            ("skill directories", self.skill_dirs.len()),
            ("terminal themes", self.themes.len()),
            ("workflows", self.workflows.len()),
        ]
        .into_iter()
        .filter(|(_, count)| *count != 0)
        .collect();
        let node_runtime_reasons = detect_node_runtime_reasons(&self.root);
        let recommended_js_runtime = (!node_runtime_reasons.is_empty()).then_some(AgentJsRuntime::Node);
        AgentPluginCompatibility {
            name: self.name.clone(),
            format: self.format.as_str(),
            version: self.version.clone(),
            js_runtime: self.js_runtime.engine,
            recommended_js_runtime,
            node_runtime_reasons,
            components,
            cordis_dependencies: self.cordis_dependencies.clone(),
        }
    }
}

impl AgentPluginCompatibility {
    pub fn component_summary(&self) -> String {
        let base = if self.components.is_empty() {
            "No plugin components discovered.".to_owned()
        } else {
            let components = self
                .components
                .iter()
                .map(|(label, count)| format!("{label} ({count})"))
                .collect::<Vec<_>>()
                .join(", ");
            format!("Discovered components: {components}.")
        };
        if self.recommended_js_runtime == Some(AgentJsRuntime::Node)
            && self.js_runtime != AgentJsRuntime::Node
            && !self.node_runtime_reasons.is_empty()
        {
            format!(
                "{base}\nRecommended JS runtime: node ({}). Install with `--js-runtime node` or set `package.js_runtime = \"node\"`.",
                self.node_runtime_reasons.join("; ")
            )
        } else {
            base
        }
    }
}
