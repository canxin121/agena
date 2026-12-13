//! Prompt layer configuration and fragment files.
//!
//! Fragments live in `prompts/<id>.md` files with YAML front matter. Each
//! configuration layer selects fragments by id, hides inherited ones, and may
//! truncate everything broader.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use agena_prompt_layers::{
    BOT_INSTRUCTIONS_ID, FragmentId, LayerMode, LayerSource, MAX_FRAGMENT_BYTES, PromptContext,
    PromptError, PromptFragment, PromptLayer, PromptResolution, PromptScope,
    resolve_with_builtin_aliases, validate_compositions,
};
use agena_runtime_contracts::identity::{
    canonical_builtin_prompt_id, is_builtin_prompt, mcp_builtin_prompt_sections,
    reusable_prompt_fragments,
};

use crate::ConfigError;

/// One scope's prompt layer plus its route-scoped overlays.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PromptScopeConfig {
    pub mode: LayerMode,
    pub order: Vec<FragmentId>,
    pub disabled: Vec<FragmentId>,
    pub inline: Vec<PromptFragment>,
    /// Reusable saved prompts; these are NOT applied until an order references them.
    pub library: Vec<PromptFragment>,
    /// Named categories can exist independently of their member fragments.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub categories: Vec<String>,
    /// Layers that participate only when the request route matches `match`.
    pub models: Vec<ModelPromptConfig>,
}

impl PromptScopeConfig {
    /// Returns `true` when this scope defines no prompt mode override, ordering, fragments, categories, or model layers.
    pub fn is_empty(&self) -> bool {
        self.mode == LayerMode::Append
            && self.order.is_empty()
            && self.disabled.is_empty()
            && self.inline.is_empty()
            && self.library.is_empty()
            && self.categories.is_empty()
            && self.models.is_empty()
    }

    /// Projects this scope's base prompt-layer settings into a `PromptLayer`.
    pub fn layer(&self) -> PromptLayer {
        PromptLayer {
            mode: self.mode,
            order: self.order.clone(),
            disabled: self.disabled.clone(),
            inline: self.inline.clone(),
        }
    }

    /// Validates this scope's prompt layer, category names, saved library entries, and model-scoped layers.
    pub fn validate(&self) -> Result<(), String> {
        self.layer().validate().map_err(|error| error.to_string())?;
        let mut categories = BTreeSet::new();
        for name in &self.categories {
            if name.is_empty() || name.trim() != name || name.chars().any(char::is_control) {
                return Err("prompt categories need a non-empty, trimmed name".to_owned());
            }
            if !categories.insert(name) {
                return Err(format!(
                    "prompt category `{name}` is defined more than once"
                ));
            }
        }
        let library_layer = PromptLayer {
            inline: self.library.clone(),
            ..PromptLayer::default()
        };
        library_layer
            .validate()
            .map_err(|error| error.to_string())?;
        for fragment in &self.library {
            if self.inline.iter().any(|inline| inline.id == fragment.id) {
                return Err(format!(
                    "saved prompt `{}` conflicts with an inline fragment in the same scope",
                    fragment.id
                ));
            }
        }
        for model in &self.models {
            model.validate()?;
        }
        Ok(())
    }
}

/// A route-scoped layer such as `anthropic/*`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ModelPromptConfig {
    #[serde(rename = "match")]
    pub match_pattern: String,
    pub mode: LayerMode,
    pub order: Vec<FragmentId>,
    pub disabled: Vec<FragmentId>,
    pub inline: Vec<PromptFragment>,
}

impl ModelPromptConfig {
    /// Projects this model-scoped entry into a `PromptLayer`.
    pub fn layer(&self) -> PromptLayer {
        PromptLayer {
            mode: self.mode,
            order: self.order.clone(),
            disabled: self.disabled.clone(),
            inline: self.inline.clone(),
        }
    }

    /// Validates the `match` pattern and underlying prompt layer of this model-scoped entry.
    pub fn validate(&self) -> Result<(), String> {
        if self.match_pattern.trim().is_empty() {
            return Err("model prompt layer requires a non-empty `match` pattern".to_owned());
        }
        self.layer().validate().map_err(|error| error.to_string())
    }
}

/// Both configuration layers, in render order (global first).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct PromptLayersConfig {
    pub global: PromptScopeConfig,
    pub workspace: PromptScopeConfig,
    /// Global fragment directory, resolved from the configuration location.
    pub global_dir: PathBuf,
    /// Workspace fragment directory, resolved from the workspace root.
    pub workspace_dir: PathBuf,
}

impl PromptLayersConfig {
    /// Load fragment bodies for one scope; missing directories are empty.
    pub fn library(&self, scope: PromptScope) -> Result<FragmentLibrary, ConfigError> {
        let (dir, saved) = match scope {
            PromptScope::Global => (&self.global_dir, &self.global.library),
            PromptScope::Workspace => (&self.workspace_dir, &self.workspace.library),
            PromptScope::Builtin
            | PromptScope::Runtime
            | PromptScope::Model
            | PromptScope::Profile
            | PromptScope::Session
            | PromptScope::Bot
            | PromptScope::Request => {
                return Ok(FragmentLibrary::default());
            }
        };
        let mut library = load_library(dir)?;
        // Explicitly saved entries take precedence over legacy Markdown files.
        for fragment in saved {
            library.insert(fragment.id.clone(), fragment.clone());
        }
        if scope == PromptScope::Global {
            library.extend(
                reusable_prompt_fragments().map(|fragment| (fragment.id.clone(), fragment)),
            );
        }
        Ok(library)
    }

    /// Returns the scope configuration for `PromptScope::Global` or `PromptScope::Workspace`.
    pub fn scope(&self, scope: PromptScope) -> Option<&PromptScopeConfig> {
        match scope {
            PromptScope::Global => Some(&self.global),
            PromptScope::Workspace => Some(&self.workspace),
            _ => None,
        }
    }

    /// Returns `true` when neither global nor workspace prompt configurations or directories are set.
    pub fn is_empty(&self) -> bool {
        self.global.is_empty()
            && self.workspace.is_empty()
            && self.global_dir.as_os_str().is_empty()
            && self.workspace_dir.as_os_str().is_empty()
    }

    /// Validates both global and workspace prompt scope configurations.
    pub fn validate(&self) -> Result<(), ConfigError> {
        self.global.validate().map_err(ConfigError::Validation)?;
        self.workspace.validate().map_err(ConfigError::Validation)
    }

    /// Fail when a layer references an id that no file or inline fragment provides.
    pub fn check_libraries(&self) -> Result<(), ConfigError> {
        let mut inherited = self.library(PromptScope::Global)?;
        for fragment in &self.global.inline {
            inherited.insert(fragment.id.clone(), fragment.clone());
        }
        for (scope, config) in [
            (PromptScope::Global, &self.global),
            (PromptScope::Workspace, &self.workspace),
        ] {
            let mut library = inherited.clone();
            if scope == PromptScope::Workspace {
                library.extend(self.library(scope)?);
            }
            library.extend(
                config
                    .inline
                    .iter()
                    .cloned()
                    .map(|fragment| (fragment.id.clone(), fragment)),
            );
            validate_compositions(&library, scope).map_err(|error| {
                ConfigError::Validation(format!("{} prompts: {error}", scope.as_str()))
            })?;
            let dir = if scope == PromptScope::Global {
                &self.global_dir
            } else {
                &self.workspace_dir
            };
            for id in &config.order {
                if !is_builtin_prompt(id) && !library.contains_key(id) {
                    return Err(ConfigError::Validation(format!(
                        "{} prompts reference `{id}`, but {} does not exist",
                        scope.as_str(),
                        dir.join(format!("{id}.md")).display()
                    )));
                }
            }
            for model in &config.models {
                for id in &model.order {
                    let inline = model.inline.iter().any(|fragment| &fragment.id == id);
                    if !is_builtin_prompt(id) && !inline && !library.contains_key(id) {
                        return Err(ConfigError::Validation(format!(
                            "{} prompts for `{}` reference `{id}`, but no fragment file or inline fragment provides it",
                            scope.as_str(),
                            model.match_pattern
                        )));
                    }
                }
            }
        }
        Ok(())
    }
}

/// Fragment bodies keyed by id.
pub type FragmentLibrary = BTreeMap<FragmentId, PromptFragment>;

/// Resolve MCP server `instructions` using the same built-in prompt source and
/// global -> workspace -> layer inheritance model as the `main` profile.
pub fn resolve_mcp_instructions(
    prompts: &PromptLayersConfig,
    mcp_layer: &PromptLayer,
    workspace: &str,
) -> Result<PromptResolution, PromptError> {
    let builtins = mcp_builtin_prompt_sections();
    let mut global_library = prompts.library(PromptScope::Global).unwrap_or_else(|_| {
        reusable_prompt_fragments()
            .map(|fragment| (fragment.id.clone(), fragment))
            .collect()
    });
    let mut workspace_library = prompts
        .library(PromptScope::Workspace)
        .unwrap_or_else(|_| BTreeMap::new());
    for fragment in &prompts.global.inline {
        global_library.insert(fragment.id.clone(), fragment.clone());
    }
    for fragment in &prompts.workspace.inline {
        workspace_library.insert(fragment.id.clone(), fragment.clone());
    }
    let mut shared_library = global_library.clone();
    shared_library.extend(workspace_library);

    let global_layer = prompts.global.layer();
    let workspace_layer = prompts.workspace.layer();
    let sources = [
        LayerSource::new(PromptScope::Global, &global_layer, &global_library),
        LayerSource::new(PromptScope::Workspace, &workspace_layer, &shared_library),
        LayerSource::new(PromptScope::Profile, mcp_layer, &shared_library),
    ];
    let context = PromptContext {
        route: None,
        workspace: workspace.to_owned(),
        platform: std::env::consts::OS.to_owned(),
        session_id: 0,
        tools_enabled: true,
    };
    resolve_with_builtin_aliases(&sources, &context, &builtins, canonical_builtin_prompt_id)
}

/// Issues found while reading a fragment directory.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct FragmentIssue {
    pub path: PathBuf,
    pub message: String,
}

/// Read every `*.md` fragment in `dir`. Unreadable or invalid files are
/// reported instead of silently skipped.
pub fn load_library(dir: &Path) -> Result<FragmentLibrary, ConfigError> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => {
            return Err(ConfigError::ReadFile {
                path: dir.to_path_buf(),
                source: error,
            });
        }
    };
    let mut library = FragmentLibrary::new();
    for entry in entries {
        let entry = entry.map_err(|source| ConfigError::ReadFile {
            path: dir.to_path_buf(),
            source,
        })?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("md") {
            continue;
        }
        let text = std::fs::read_to_string(&path).map_err(|source| ConfigError::ReadFile {
            path: path.clone(),
            source,
        })?;
        let id = match path.file_stem().and_then(|stem| stem.to_str()) {
            Some(stem) => FragmentId::parse(stem)
                .map_err(|error| ConfigError::Validation(format!("{}: {error}", path.display())))?,
            None => continue,
        };
        library.insert(id.clone(), parse_fragment(id, &text, &path)?);
    }
    Ok(library)
}

#[derive(Debug, Default, Deserialize, Serialize)]
#[serde(default, deny_unknown_fields)]
struct FragmentFrontMatter {
    title: Option<String>,
    category: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    parts: Vec<FragmentId>,
    when: Option<agena_prompt_layers::PromptCondition>,
}

/// Parse a fragment file: optional YAML front matter followed by the body.
pub fn parse_fragment(
    id: FragmentId,
    text: &str,
    path: &Path,
) -> Result<PromptFragment, ConfigError> {
    if id.as_str() == BOT_INSTRUCTIONS_ID {
        return Err(ConfigError::Validation(format!(
            "{}: this prompt ID is reserved for Bot instructions",
            path.display()
        )));
    }
    if id.is_builtin() || id.is_reusable_builtin() {
        return Err(ConfigError::Validation(format!(
            "{}: built-in prompt IDs are reserved",
            path.display()
        )));
    }
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let (front_matter, body) = if let Some(rest) = text.strip_prefix("---\n") {
        let Some((front, body)) = rest.split_once("\n---") else {
            return Err(ConfigError::Validation(format!(
                "{}: front matter is missing its closing ---",
                path.display()
            )));
        };
        (Some(front), body.trim_start_matches(['\r', '\n']))
    } else {
        (None, text)
    };
    let meta: FragmentFrontMatter = match front_matter {
        Some(front) => serde_yaml::from_str(front).map_err(|error| {
            ConfigError::Validation(format!(
                "{}: invalid fragment front matter: {error}",
                path.display()
            ))
        })?,
        None => FragmentFrontMatter::default(),
    };
    if body.len() > MAX_FRAGMENT_BYTES {
        return Err(ConfigError::Validation(format!(
            "{}: fragment body is {} bytes; the limit is {MAX_FRAGMENT_BYTES}",
            path.display(),
            body.len()
        )));
    }
    Ok(PromptFragment {
        id,
        title: meta.title.unwrap_or_default(),
        category: meta.category.unwrap_or_default(),
        body: body.to_owned(),
        parts: meta.parts,
        when: meta.when.unwrap_or_default(),
    })
}

/// Render a fragment file, preserving front matter for title and conditions.
pub fn render_fragment(fragment: &PromptFragment) -> String {
    if fragment.title.is_empty()
        && fragment.category.is_empty()
        && fragment.parts.is_empty()
        && fragment.when.is_empty()
    {
        return fragment.body.clone();
    }
    let front = serde_yaml::to_string(&FragmentFrontMatter {
        title: (!fragment.title.is_empty()).then(|| fragment.title.clone()),
        category: (!fragment.category.is_empty()).then(|| fragment.category.clone()),
        parts: fragment.parts.clone(),
        when: (!fragment.when.is_empty()).then(|| fragment.when.clone()),
    })
    .unwrap_or_default();
    format!("---\n{}---\n{}", front, fragment.body)
}

/// Create or replace one fragment file. Callers own path permissions.
pub fn write_fragment(dir: &Path, fragment: &PromptFragment) -> Result<PathBuf, ConfigError> {
    if fragment.id.as_str() == BOT_INSTRUCTIONS_ID {
        return Err(ConfigError::Validation(format!(
            "`{BOT_INSTRUCTIONS_ID}` is reserved for Bot instructions"
        )));
    }
    if fragment.id.is_builtin() || fragment.id.is_reusable_builtin() {
        return Err(ConfigError::Validation(format!(
            "`{}` is a built-in prompt ID",
            fragment.id
        )));
    }
    std::fs::create_dir_all(dir).map_err(|source| ConfigError::ReadFile {
        path: dir.to_path_buf(),
        source,
    })?;
    let path = dir.join(format!("{}.md", fragment.id));
    if fragment.body.len() > MAX_FRAGMENT_BYTES {
        return Err(ConfigError::Validation(format!(
            "{}: fragment body is {} bytes; the limit is {MAX_FRAGMENT_BYTES}",
            path.display(),
            fragment.body.len()
        )));
    }
    std::fs::write(&path, render_fragment(fragment)).map_err(|source| ConfigError::ReadFile {
        path: path.clone(),
        source,
    })?;
    Ok(path)
}

/// Remove one fragment file; a missing file is not an error.
pub fn delete_fragment(dir: &Path, id: &FragmentId) -> Result<(), ConfigError> {
    let path = dir.join(format!("{id}.md"));
    match std::fs::remove_file(&path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(source) => Err(ConfigError::ReadFile { path, source }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(name: &str) -> FragmentId {
        FragmentId::parse(name).unwrap()
    }

    #[test]
    fn front_matter_carries_title_and_conditions() {
        let fragment = parse_fragment(
            id("style"),
            "---\ntitle: House style\nwhen:\n  models: [\"anthropic/*\"]\n  requires_tools: true\n---\nKeep answers short.\n",
            Path::new("style.md"),
        )
        .unwrap();
        assert_eq!(fragment.title, "House style");
        assert_eq!(fragment.body, "Keep answers short.\n");
        assert_eq!(fragment.when.models, vec!["anthropic/*".to_owned()]);
        assert_eq!(fragment.when.requires_tools, Some(true));
    }

    #[test]
    fn plain_markdown_is_a_fragment_body() {
        let fragment = parse_fragment(id("plain"), "Just text.\n", Path::new("plain.md")).unwrap();
        assert!(fragment.title.is_empty());
        assert_eq!(fragment.body, "Just text.\n");
    }

    #[test]
    fn resolve_mcp_instructions_matches_main_layering_semantics() {
        let mut prompts = PromptLayersConfig::default();
        prompts.global.library.push(PromptFragment::new(
            id("shared-rule"),
            "Global library rule.",
        ));
        prompts.global.order.push(id("shared-rule"));
        // Even if global order references host-only `agena.system.rich-output`,
        // MCP resolution keeps it inactive without failing.
        prompts.global.order.push(id("agena.system.rich-output"));
        prompts.workspace.inline.push(PromptFragment::new(
            id("ws-rule"),
            "Workspace rule for {{workspace}}.",
        ));
        prompts.workspace.order.push(id("ws-rule"));

        // Default append layer inherits global + workspace on top of MCP built-ins.
        let append_layer = PromptLayer {
            mode: LayerMode::Append,
            order: vec![id("agena.profile.read-only"), id("mcp-local")],
            disabled: Vec::new(),
            inline: vec![PromptFragment::new(id("mcp-local"), "MCP extra guidance.")],
        };
        let resolved = resolve_mcp_instructions(&prompts, &append_layer, "/tmp/demo").unwrap();
        let ids: Vec<_> = resolved.fragments.iter().map(|f| f.id.as_str()).collect();
        assert!(ids.contains(&"agena.system.identity"));
        assert!(ids.contains(&"agena.system.tools"));
        assert!(ids.contains(&"agena.system.communication"));
        assert!(!ids.contains(&"agena.system.rich-output"));
        assert!(ids.contains(&"shared-rule"));
        assert!(ids.contains(&"ws-rule"));
        assert!(ids.contains(&"agena.profile.read-only"));
        assert!(ids.contains(&"mcp-local"));
        assert!(resolved.text.contains("## Markdown"));
        assert!(!resolved.text.contains("agena-preview"));
        assert!(!resolved.text.contains("inline-ui"));
        assert!(resolved.text.contains("Global library rule."));
        assert!(resolved.text.contains("Workspace rule for /tmp/demo."));
        assert!(resolved.text.contains("MCP extra guidance."));

        // Replace mode drops inherited global/workspace optional fragments while
        // preserving MCP built-ins and appending the MCP layer's own fragments.
        let replace_layer = PromptLayer {
            mode: LayerMode::Replace,
            order: vec![id("mcp-only")],
            disabled: Vec::new(),
            inline: vec![PromptFragment::new(
                id("mcp-only"),
                "Only MCP instructions.",
            )],
        };
        let replaced = resolve_mcp_instructions(&prompts, &replace_layer, "/tmp/demo").unwrap();
        let replaced_ids: Vec<_> = replaced.fragments.iter().map(|f| f.id.as_str()).collect();
        assert!(replaced_ids.contains(&"agena.system.identity"));
        assert!(replaced_ids.contains(&"agena.system.tools"));
        assert!(replaced_ids.contains(&"agena.system.communication"));
        assert!(!replaced_ids.contains(&"agena.system.rich-output"));
        assert!(!replaced_ids.contains(&"shared-rule"));
        assert!(!replaced_ids.contains(&"ws-rule"));
        assert!(replaced_ids.contains(&"mcp-only"));
        assert!(!replaced.text.contains("Global library rule."));
        assert!(replaced.text.contains("Only MCP instructions."));
    }

    #[test]
    fn rendered_fragments_round_trip() {
        let fragment = PromptFragment {
            id: id("round"),
            title: "Round trip".to_owned(),
            category: "writing".to_owned(),
            body: "Body\n".to_owned(),
            parts: Vec::new(),
            when: agena_prompt_layers::PromptCondition {
                models: vec!["local/*".to_owned()],
                requires_tools: None,
            },
        };
        let text = render_fragment(&fragment);
        let parsed = parse_fragment(id("round"), &text, Path::new("round.md")).unwrap();
        assert_eq!(parsed.title, fragment.title);
        assert_eq!(parsed.category, fragment.category);
        assert_eq!(parsed.body, fragment.body);
        assert_eq!(parsed.when.models, fragment.when.models);
    }

    #[test]
    fn invalid_front_matter_is_rejected_with_the_path() {
        let error =
            parse_fragment(id("bad"), "---\ntitle: [\n---\nBody", Path::new("bad.md")).unwrap_err();
        assert!(error.to_string().contains("bad.md"));
    }

    #[test]
    fn library_round_trips_through_the_filesystem() {
        let dir = tempfile::tempdir().unwrap();
        let fragment = PromptFragment::new(id("disk"), "On disk.\n");
        write_fragment(dir.path(), &fragment).unwrap();
        let library = load_library(dir.path()).unwrap();
        assert_eq!(library.get(&id("disk")).unwrap().body, "On disk.\n");
        delete_fragment(dir.path(), &id("disk")).unwrap();
        assert!(load_library(dir.path()).unwrap().is_empty());
    }
}
