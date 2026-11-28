use std::{
    collections::BTreeMap,
    io::{self, Read},
    path::{Path, PathBuf},
};

use agena_domain::{
    PathAccessModes, PathPermissionConfig, PathPermissionMode, PermissionConfig, PermissionMode,
    SHELL_COMMAND_RULE_GROUP, ToolPermissionConfig, ToolPermissionRules,
};
use agena_plugin_host::sdk::ImportedConfigChangeSource;
use cap_fs_ext::OpenOptionsSyncExt;
use cap_std::fs::{Dir, OpenOptions};
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::Deserialize;
use sha2::{Digest, Sha256};

const MAX_SETTINGS_BYTES: u64 = 1024 * 1024;
const PROJECT_SETTINGS: [(ImportedConfigChangeSource, &str); 2] = [
    (
        ImportedConfigChangeSource::ProjectSettings,
        ".claude/settings.json",
    ),
    (
        ImportedConfigChangeSource::LocalSettings,
        ".claude/settings.local.json",
    ),
];

/// Returns the user's Claude configuration directory (`~/.claude`, honoring
/// `AGENA_CLAUDE_USER_DIR` and `CLAUDE_CONFIG_DIR` overrides).
pub fn claude_user_dir() -> Option<PathBuf> {
    if let Ok(raw) = std::env::var("AGENA_CLAUDE_USER_DIR")
        .or_else(|_| std::env::var("CLAUDE_CONFIG_DIR"))
    {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return Some(PathBuf::from(trimmed));
        }
    }
    user_home_dir().map(|home| home.join(".claude"))
}

/// Returns the managed/policy Claude settings file path (honoring
/// `AGENA_CLAUDE_MANAGED_SETTINGS_PATH` / `CLAUDE_MANAGED_SETTINGS_PATH`, else
/// the platform standard managed-settings.json path).
pub fn claude_managed_settings_path() -> PathBuf {
    if let Ok(raw) = std::env::var("AGENA_CLAUDE_MANAGED_SETTINGS_PATH")
        .or_else(|_| std::env::var("CLAUDE_MANAGED_SETTINGS_PATH"))
    {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    #[cfg(target_os = "macos")]
    {
        PathBuf::from("/Library/Application Support/ClaudeCode/managed-settings.json")
    }
    #[cfg(windows)]
    {
        let base = std::env::var("ProgramData").unwrap_or_else(|_| r"C:\ProgramData".into());
        PathBuf::from(base)
            .join("ClaudeCode")
            .join("managed-settings.json")
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        PathBuf::from("/etc/claude-code/managed-settings.json")
    }
}

/// Returns the directory containing managed Claude settings and managed `CLAUDE.md`.
pub fn claude_managed_dir() -> Option<PathBuf> {
    claude_managed_settings_path()
        .parent()
        .map(Path::to_path_buf)
}

pub(super) fn user_home_dir() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|value| !value.is_empty())
        .map(PathBuf::from)
}

pub fn claude_project_settings_paths(
    workspace: &Path,
) -> [(ImportedConfigChangeSource, PathBuf); 2] {
    PROJECT_SETTINGS.map(|(source, path)| (source, workspace.join(path)))
}

/// Full ordered list of watched Claude settings files across all 4 precedence
/// layers: User, Project, Local, Managed (Policy).
pub fn claude_settings_paths(workspace: &Path) -> Vec<(ImportedConfigChangeSource, PathBuf)> {
    let mut paths = Vec::with_capacity(4);
    if let Some(user_dir) = claude_user_dir() {
        paths.push((
            ImportedConfigChangeSource::UserSettings,
            user_dir.join("settings.json"),
        ));
    }
    paths.extend(claude_project_settings_paths(workspace));
    paths.push((
        ImportedConfigChangeSource::PolicySettings,
        claude_managed_settings_path(),
    ));
    paths
}

/// Returns true when an environment variable name is a dynamic loader, shell
/// startup hook, or internal Agena control variable that imported Claude
/// settings/hooks must never inject.
pub fn is_blocked_claude_env_key(name: &str) -> bool {
    let upper = name.trim().to_ascii_uppercase();
    if upper.is_empty()
        || !upper
            .bytes()
            .next()
            .is_some_and(|byte| byte == b'_' || byte.is_ascii_alphabetic())
        || !upper
            .bytes()
            .all(|byte| byte == b'_' || byte.is_ascii_alphanumeric())
    {
        return true;
    }
    upper.starts_with("LD_")
        || upper.starts_with("DYLD_")
        || upper.starts_with("AGENA_")
        || matches!(
            upper.as_str(),
            "BASH_ENV"
                | "ENV"
                | "PROMPT_COMMAND"
                | "PS4"
                | "IFS"
                | "ZDOTDIR"
                | "NODE_OPTIONS"
                | "PYTHONSTARTUP"
                | "PYTHONPATH"
                | "PERL5OPT"
                | "RUBYOPT"
                | "JAVA_TOOL_OPTIONS"
                | "GIT_SSH_COMMAND"
                | "GIT_EXEC_PATH"
        )
}

/// Immutable Claude settings loaded across User, Project, Local, and Managed
/// layers at publication time.
pub struct ClaudeInstructionSettings {
    root: PathBuf,
    excludes: GlobSet,
    digests: Vec<(ImportedConfigChangeSource, PathBuf, Option<[u8; 32]>)>,
    env: BTreeMap<String, String>,
    additional_directories: Vec<PathBuf>,
    permission_allows: PermissionConfig,
    permission_restrictions: PermissionConfig,
}

impl ClaudeInstructionSettings {
    pub fn load(workspace: &Path) -> Self {
        let root = workspace
            .canonicalize()
            .unwrap_or_else(|_| workspace.to_owned());
        let sources = claude_settings_paths(&root);
        let mut patterns = GlobSetBuilder::new();
        let mut digests = Vec::with_capacity(sources.len());
        let mut env = BTreeMap::new();
        let mut additional_directories = Vec::new();
        let mut allow_rules = Vec::new();
        let mut ask_rules = Vec::new();
        let mut deny_rules = Vec::new();

        for (source, path) in sources {
            let bytes = match read_settings_path(&path) {
                Ok(bytes) => bytes,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    digests.push((source, path, None));
                    continue;
                }
                Err(error) => {
                    tracing::warn!(settings = %path.display(), %error, "could not load Claude settings");
                    digests.push((source, path, None));
                    continue;
                }
            };
            digests.push((source, path.clone(), Some(Sha256::digest(&bytes).into())));
            let Ok(settings) = serde_json::from_slice::<Settings>(&bytes) else {
                tracing::warn!(
                    settings = %path.display(),
                    "invalid Claude settings JSON"
                );
                continue;
            };
            for pattern in settings.excludes {
                #[cfg(windows)]
                let pattern = pattern.replace('\\', "/");
                match GlobBuilder::new(&pattern)
                    .literal_separator(true)
                    .case_insensitive(cfg!(windows))
                    .build()
                {
                    Ok(glob) => {
                        patterns.add(glob);
                    }
                    Err(_) => {
                        tracing::warn!(
                            settings = %path.display(),
                            "ignored invalid claudeMdExcludes glob"
                        )
                    }
                }
            }
            let is_project_layer = matches!(
                source,
                ImportedConfigChangeSource::ProjectSettings
                    | ImportedConfigChangeSource::LocalSettings
            );
            for (key, value) in settings.env {
                if is_blocked_claude_env_key(&key)
                    || (is_project_layer && key.eq_ignore_ascii_case("PATH"))
                    || value.contains('\0')
                    || value.len() > 64 * 1024
                {
                    continue;
                }
                env.insert(key, value);
            }
            if let Some(perms) = settings.permissions {
                allow_rules.extend(perms.allow);
                ask_rules.extend(perms.ask);
                deny_rules.extend(perms.deny);
                for raw_dir in perms.additional_directories {
                    if let Some(resolved) = resolve_additional_directory(&root, &raw_dir)
                        && !additional_directories.contains(&resolved)
                    {
                        additional_directories.push(resolved);
                    }
                }
            }
        }
        let excludes = patterns.build().unwrap_or_else(|error| {
            tracing::warn!(%error, "could not compile Claude instruction exclusions");
            GlobSet::empty()
        });
        let (permission_allows, permission_restrictions) = compile_claude_permissions(
            &root,
            &allow_rules,
            &ask_rules,
            &deny_rules,
            &additional_directories,
        );
        Self {
            root,
            excludes,
            digests,
            env,
            additional_directories,
            permission_allows,
            permission_restrictions,
        }
    }

    /// Compare the exact files used to build two snapshots, including changes
    /// made after the watcher sampled their modification times.
    pub fn changed_paths(&self, previous: &Self) -> Vec<PathBuf> {
        let mut changed = Vec::new();
        for (source, path, digest) in &self.digests {
            let prev = previous
                .digests
                .iter()
                .find(|(s, p, _)| s == source && p == path)
                .and_then(|(_, _, d)| *d);
            if *digest != prev {
                changed.push(path.clone());
            }
        }
        changed
    }

    pub fn env(&self) -> &BTreeMap<String, String> {
        &self.env
    }

    pub fn additional_directories(&self) -> &[PathBuf] {
        &self.additional_directories
    }

    pub fn permission_allows(&self) -> &PermissionConfig {
        &self.permission_allows
    }

    pub fn permission_restrictions(&self) -> &PermissionConfig {
        &self.permission_restrictions
    }

    /// Combine Claude settings permissions with Agena's configured policy
    /// without ever weakening Agena's explicit `Deny` rules or ceilings:
    /// - Claude `allow` acts only beneath Agena's explicit rules (if Agena
    ///   denies or asks for a tool/path, Agena wins).
    /// - Claude `ask` tightens `Allow` -> `Ask` without loosening `Deny`.
    /// - Claude `deny` (especially from Managed/Project/User policy) always
    ///   restricts the effective policy.
    pub fn apply_permissions(&self, agena: &PermissionConfig) -> PermissionConfig {
        if self.permission_allows.is_empty() && self.permission_restrictions.is_empty() {
            return agena.clone();
        }
        let mut merged = self.permission_allows.merged_with(agena);
        if let Some(restrictions) = self.permission_restrictions.tools.as_ref() {
            let tools = merged
                .tools
                .get_or_insert_with(ToolPermissionConfig::default);
            for (name, mode) in &restrictions.names {
                match (tools.names.get(name).copied(), *mode) {
                    (Some(PermissionMode::Deny), _) => {}
                    (_, PermissionMode::Deny) => {
                        tools.names.insert(name.clone(), PermissionMode::Deny);
                    }
                    (Some(PermissionMode::Ask), PermissionMode::Ask) => {}
                    (_, PermissionMode::Ask) => {
                        tools.names.insert(name.clone(), PermissionMode::Ask);
                    }
                    _ => {}
                }
            }
            if let Some(ToolPermissionRules::Ordered(cmd_rules)) =
                restrictions.rules.get(SHELL_COMMAND_RULE_GROUP)
            {
                let entry = tools
                    .rules
                    .entry(SHELL_COMMAND_RULE_GROUP.to_owned())
                    .or_insert_with(|| ToolPermissionRules::Ordered(Default::default()));
                if let ToolPermissionRules::Ordered(existing) = entry {
                    for (pattern, mode) in cmd_rules {
                        match (existing.get(pattern).copied(), *mode) {
                            (Some(PermissionMode::Deny), _) => {}
                            (_, PermissionMode::Deny) => {
                                existing.insert(pattern.clone(), PermissionMode::Deny);
                            }
                            (_, PermissionMode::Ask) => {
                                existing.insert(pattern.clone(), PermissionMode::Ask);
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
        if let Some(path_restrictions) = self.permission_restrictions.path.as_ref() {
            let paths = merged
                .path
                .get_or_insert_with(PathPermissionConfig::default);
            for (rule_path, modes) in &path_restrictions.rules {
                if modes.sandbox_mode() == Ok(PathPermissionMode::Deny) {
                    paths.rules.insert(rule_path.clone(), modes.clone());
                } else if !paths.rules.contains_key(rule_path) {
                    paths.rules.insert(rule_path.clone(), modes.clone());
                }
            }
        }
        merged
    }

    pub(super) fn applies_to(&self, workspace: &Path) -> bool {
        self.root == workspace && !self.excludes.is_empty()
    }

    pub(super) fn excludes(&self, path: &Path) -> bool {
        if self.excludes.is_match(path) {
            return true;
        }
        #[cfg(windows)]
        {
            let spelling = path.to_string_lossy();
            if let Some(unc) = spelling.strip_prefix(r"\\?\UNC\") {
                return self.excludes.is_match(format!("//{unc}"));
            }
            if let Some(path) = spelling.strip_prefix(r"\\?\") {
                return self.excludes.is_match(path);
            }
        }
        false
    }
}

#[derive(Deserialize, Default)]
struct Settings {
    #[serde(default, rename = "claudeMdExcludes")]
    excludes: Vec<String>,
    #[serde(default)]
    env: BTreeMap<String, String>,
    #[serde(default)]
    permissions: Option<ClaudePermissions>,
}

#[derive(Deserialize, Default)]
struct ClaudePermissions {
    #[serde(default)]
    allow: Vec<String>,
    #[serde(default)]
    ask: Vec<String>,
    #[serde(default)]
    deny: Vec<String>,
    #[serde(default, rename = "additionalDirectories")]
    additional_directories: Vec<String>,
}

fn resolve_additional_directory(workspace: &Path, raw: &str) -> Option<PathBuf> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    let candidate = if let Some(rest) = trimmed
        .strip_prefix("~/")
        .or_else(|| trimmed.strip_prefix("~\\"))
    {
        user_home_dir()?.join(rest)
    } else if trimmed == "~" {
        user_home_dir()?
    } else {
        let path = PathBuf::from(trimmed);
        if path.is_absolute() {
            path
        } else {
            workspace.join(path)
        }
    };
    let canonical = candidate.canonicalize().ok()?;
    canonical.is_dir().then_some(canonical)
}

fn compile_claude_permissions(
    workspace: &Path,
    allow_rules: &[String],
    ask_rules: &[String],
    deny_rules: &[String],
    additional_directories: &[PathBuf],
) -> (PermissionConfig, PermissionConfig) {
    let mut allows = PermissionConfig::default();
    let mut restrictions = PermissionConfig::default();
    for dir in additional_directories {
        if let Some(path_str) = dir.to_str() {
            allows
                .path
                .get_or_insert_with(PathPermissionConfig::default)
                .rules
                .insert(
                    path_str.to_owned(),
                    PathAccessModes::from_mode(PathPermissionMode::Readonly),
                );
        }
    }
    for rule in allow_rules {
        apply_claude_permission_rule(workspace, rule, PermissionMode::Allow, &mut allows);
    }
    for rule in ask_rules {
        apply_claude_permission_rule(workspace, rule, PermissionMode::Ask, &mut restrictions);
    }
    for rule in deny_rules {
        apply_claude_permission_rule(workspace, rule, PermissionMode::Deny, &mut restrictions);
    }
    if let Some(paths) = allows.path.as_mut()
        && paths.normalize_rules().is_err()
    {
        allows.path = None;
    }
    if let Some(paths) = restrictions.path.as_mut()
        && paths.normalize_rules().is_err()
    {
        restrictions.path = None;
    }
    (allows, restrictions)
}

fn apply_claude_permission_rule(
    workspace: &Path,
    raw: &str,
    mode: PermissionMode,
    target: &mut PermissionConfig,
) {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    let (tool_name, specifier) = match trimmed.split_once('(') {
        Some((name, rest)) if rest.ends_with(')') => (name.trim(), Some(rest[..rest.len() - 1].trim())),
        _ => (trimmed, None),
    };
    match tool_name {
        "Bash" => {
            let tools = target
                .tools
                .get_or_insert_with(ToolPermissionConfig::default);
            match specifier.filter(|s| !s.is_empty() && *s != "*") {
                Some(pattern) => {
                    let normalized = pattern
                        .strip_suffix(":*")
                        .map(|prefix| format!("{prefix} *"))
                        .unwrap_or_else(|| pattern.to_owned());
                    let entry = tools
                        .rules
                        .entry(SHELL_COMMAND_RULE_GROUP.to_owned())
                        .or_insert_with(|| ToolPermissionRules::Ordered(Default::default()));
                    if let ToolPermissionRules::Ordered(map) = entry {
                        map.insert(normalized, mode);
                    }
                }
                None => {
                    tools.names.insert("agena.shell.exec".into(), mode);
                    tools.names.insert("agena.shell.spawn".into(), mode);
                }
            }
        }
        "Read" | "Edit" | "Write" => {
            if let Some(spec) = specifier.filter(|s| !s.is_empty()) {
                let normalized = normalize_claude_path_rule(workspace, spec);
                if let Some(path_str) = normalized {
                    let access = match (tool_name, mode) {
                        (_, PermissionMode::Deny) => PathAccessModes::from_mode(PathPermissionMode::Deny),
                        ("Read", PermissionMode::Allow) => {
                            PathAccessModes::from_mode(PathPermissionMode::Readonly)
                        }
                        ("Edit" | "Write", PermissionMode::Allow) => {
                            PathAccessModes::from_mode(PathPermissionMode::Readwrite)
                        }
                        _ => return,
                    };
                    let paths = target
                        .path
                        .get_or_insert_with(PathPermissionConfig::default);
                    paths.rules.insert(path_str, access);
                }
            } else {
                let agena_tools: &[&str] = match tool_name {
                    "Read" => &["agena.fs.read", "agena.fs.read_many"],
                    "Edit" => &["agena.fs.replace", "agena.fs.apply_patch"],
                    "Write" => &["agena.fs.write", "agena.fs.apply_patch"],
                    _ => return,
                };
                let tools = target
                    .tools
                    .get_or_insert_with(ToolPermissionConfig::default);
                for name in agena_tools {
                    tools.names.insert((*name).into(), mode);
                }
            }
        }
        "WebFetch" => {
            if specifier.is_none() {
                target
                    .tools
                    .get_or_insert_with(ToolPermissionConfig::default)
                    .names
                    .insert("agena.web.fetch".into(), mode);
            }
        }
        "WebSearch" => {
            target
                .tools
                .get_or_insert_with(ToolPermissionConfig::default)
                .names
                .insert("agena.web.search".into(), mode);
        }
        "Glob" => {
            target
                .tools
                .get_or_insert_with(ToolPermissionConfig::default)
                .names
                .insert("agena.fs.glob".into(), mode);
        }
        "Grep" => {
            target
                .tools
                .get_or_insert_with(ToolPermissionConfig::default)
                .names
                .insert("agena.fs.grep".into(), mode);
        }
        other if other.starts_with("mcp__") || other.contains('.') => {
            target
                .tools
                .get_or_insert_with(ToolPermissionConfig::default)
                .names
                .insert(other.to_owned(), mode);
        }
        _ => {}
    }
}

fn normalize_claude_path_rule(workspace: &Path, spec: &str) -> Option<String> {
    let stripped = spec
        .trim()
        .trim_end_matches("/**")
        .trim_end_matches("/*");
    if stripped.is_empty() || stripped.contains('*') || stripped.contains('?') {
        return None;
    }
    let path = if let Some(rest) = stripped.strip_prefix("//") {
        PathBuf::from(format!("/{rest}"))
    } else if let Some(rest) = stripped
        .strip_prefix("~/")
        .or_else(|| stripped.strip_prefix("~\\"))
    {
        user_home_dir()?.join(rest)
    } else if let Some(rest) = stripped.strip_prefix("./") {
        workspace.join(rest)
    } else if stripped.starts_with('/') {
        workspace.join(stripped.trim_start_matches('/'))
    } else {
        workspace.join(stripped)
    };
    Some(path.to_string_lossy().into_owned())
}

fn read_settings_path(path: &Path) -> io::Result<Vec<u8>> {
    let parent = path.parent().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "settings path has no parent")
    })?;
    let name = path.file_name().ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidInput, "settings path has no filename")
    })?;
    let directory = Dir::open_ambient_dir(parent, cap_std::ambient_authority())?;
    let mut options = OpenOptions::new();
    options.read(true).nonblock(true);
    let file = directory.open_with(name, &options)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected a regular file",
        ));
    }
    let mut bytes = Vec::new();
    file.take(MAX_SETTINGS_BYTES + 1).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > MAX_SETTINGS_BYTES {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "settings exceed 1 MiB",
        ));
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn claude_settings_permissions_never_weaken_agena_deny_and_enforce_claude_deny() {
        let dir = tempfile::tempdir().unwrap();
        let (allows, restrictions) = compile_claude_permissions(
            dir.path(),
            &["Bash".into(), "WebFetch".into()],
            &["Grep".into()],
            &["WebSearch".into()],
            &[],
        );
        let settings = ClaudeInstructionSettings {
            root: dir.path().to_path_buf(),
            excludes: GlobSet::empty(),
            digests: Vec::new(),
            env: BTreeMap::new(),
            additional_directories: Vec::new(),
            permission_allows: allows,
            permission_restrictions: restrictions,
        };
        let mut agena = PermissionConfig::default();
        agena
            .tools
            .get_or_insert_with(ToolPermissionConfig::default)
            .names
            .insert("agena.shell.exec".into(), PermissionMode::Deny);
        agena
            .tools
            .as_mut()
            .unwrap()
            .names
            .insert("agena.web.search".into(), PermissionMode::Allow);

        let effective = settings.apply_permissions(&agena);
        let names = &effective.tools.unwrap().names;
        // Agena explicit Deny MUST NOT be weakened by Claude allow.
        assert_eq!(names.get("agena.shell.exec"), Some(&PermissionMode::Deny));
        // Claude allow fills unset tool entries.
        assert_eq!(names.get("agena.web.fetch"), Some(&PermissionMode::Allow));
        // Claude deny tightens Agena allow.
        assert_eq!(names.get("agena.web.search"), Some(&PermissionMode::Deny));
        // Claude ask tightens unset tool entries.
        assert_eq!(names.get("agena.fs.grep"), Some(&PermissionMode::Ask));
    }

    #[test]
    fn blocked_claude_env_keys_reject_loader_and_internal_vars() {
        assert!(is_blocked_claude_env_key("LD_PRELOAD"));
        assert!(is_blocked_claude_env_key("DYLD_INSERT_LIBRARIES"));
        assert!(is_blocked_claude_env_key("AGENA_SERVER_TOKEN"));
        assert!(is_blocked_claude_env_key("NODE_OPTIONS"));
        assert!(is_blocked_claude_env_key("BASH_ENV"));
        assert!(!is_blocked_claude_env_key("MY_PROJECT_ENV"));
        assert!(!is_blocked_claude_env_key("RUST_LOG"));
    }
}
