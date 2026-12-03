use std::{
    collections::{BTreeMap, BTreeSet},
    io::Write,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex},
    time::UNIX_EPOCH,
};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::discovery::{self, Directory, DiscoveryCache, Header, Kind, Stamp};
use crate::import::{ignored_path, join_relative, path_string, read_bounded, safe_relative};
use crate::{
    DeclaredSkill, MAX_DOCUMENT_BYTES, MAX_PACKAGE_BYTES, MAX_PACKAGE_DEPTH, MAX_PACKAGE_FILES,
    Result, STATE_FILE, SkillCatalog, SkillDetail, SkillDiagnostic, SkillDiscoverySettings,
    SkillError, SkillErrorKind, SkillFile, SkillImport, SkillInstallPreview, SkillInstallResult,
    SkillMetadata, SkillResource, SkillRoot, SkillScope, SkillSource, SkillSummary,
    validate_document,
};

pub(crate) mod resource_transaction;
use resource_transaction::commit_resource;

type ReadFilter = Arc<dyn Fn(&Path) -> bool + Send + Sync>;
static MUTATIONS: Mutex<()> = Mutex::new(());

#[derive(Clone)]
pub struct SkillManager {
    workspace: PathBuf,
    global_root: PathBuf,
    additional_roots: Vec<PathBuf>,
    declared: Arc<Vec<DeclaredSkill>>,
    disabled_names: Vec<String>,
    read_filter: Option<ReadFilter>,
    instance_only: bool,
    resolved_roots: Option<Vec<SkillRoot>>,
    discovery_cache: Arc<Mutex<DiscoveryCache>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
struct PackageState {
    enabled: bool,
    source: Option<SkillSource>,
    revision: u64,
}

impl Default for PackageState {
    fn default() -> Self {
        Self {
            enabled: true,
            source: None,
            revision: 0,
        }
    }
}

/// Lowest to highest precedence. Agena's managed location wins within a scope,
/// and project packages win over user packages. Compatibility roots are read-only.
pub fn default_roots(workspace: Option<&Path>, global_root: &Path) -> Vec<SkillRoot> {
    let mut roots = Vec::new();
    if let Some(home) = std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")) {
        for name in [".codex/skills", ".claude/skills", ".agents/skills"] {
            roots.push(SkillRoot {
                path: PathBuf::from(&home)
                    .join(name)
                    .to_string_lossy()
                    .into_owned(),
                scope: SkillScope::Global,
                editable: false,
            });
        }
    }
    roots.push(SkillRoot {
        path: global_root.to_string_lossy().into_owned(),
        scope: SkillScope::Global,
        editable: true,
    });
    if let Some(workspace) = workspace {
        for name in [
            ".codex/skills",
            ".claude/skills",
            ".agents/skills",
            ".agena/skills",
        ] {
            roots.push(SkillRoot {
                path: workspace.join(name).to_string_lossy().into_owned(),
                scope: SkillScope::Workspace,
                editable: name == ".agena/skills",
            });
        }
    }
    roots
}

/// Missing metadata preserves compatibility with existing plain skill folders.
/// Malformed metadata is disabled rather than silently enabling a broken state.
pub fn package_enabled(skill_path: &Path) -> bool {
    let Some(parent) = skill_path.parent() else {
        return false;
    };
    package_enabled_override(&parent.join("SKILL.md")).unwrap_or(true)
}

pub fn package_enabled_override(skill_path: &Path) -> Option<bool> {
    let path = skill_path.parent()?.join(STATE_FILE);
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        _ => Some(
            read_state(&path)
                .map(|state| state.enabled)
                .unwrap_or(false),
        ),
    }
}

impl SkillManager {
    pub fn new(workspace: PathBuf, global_root: PathBuf) -> Self {
        Self {
            discovery_cache: discovery::workspace_cache(&workspace),
            workspace,
            global_root,
            additional_roots: Vec::new(),
            declared: Arc::default(),
            disabled_names: Vec::new(),
            read_filter: None,
            instance_only: false,
            resolved_roots: None,
        }
    }

    /// Restrict discovery to the explicitly managed instance catalog.
    pub fn with_instance_only_roots(mut self) -> Self {
        self.instance_only = true;
        self
    }

    pub fn with_additional_roots(mut self, roots: Vec<PathBuf>) -> Self {
        self.additional_roots = roots;
        self
    }

    pub fn with_declared_skills(self, skills: Vec<DeclaredSkill>) -> Self {
        self.with_shared_declared_skills(Arc::new(skills))
    }

    /// Share the immutable declarations from one plugin manifest generation.
    pub fn with_shared_declared_skills(mut self, skills: Arc<Vec<DeclaredSkill>>) -> Self {
        self.declared = skills;
        self
    }

    pub fn with_disabled_names(mut self, names: Vec<String>) -> Self {
        self.disabled_names = names;
        self
    }

    pub fn with_discovery_settings(self, settings: SkillDiscoverySettings) -> Result<Self> {
        let mut disabled = BTreeSet::new();
        for name in &settings.disabled {
            let name = name.trim().to_ascii_lowercase();
            if name.is_empty() || !disabled.insert(name) {
                return Err(SkillError::invalid(
                    "Disabled skill names must be non-empty and unique.",
                ));
            }
        }
        if !self.instance_only && !settings.additional_roots.is_empty() {
            let workspace = self.workspace.canonicalize()?;
            for root in &settings.additional_roots {
                if root.as_os_str().is_empty()
                    || root.components().any(|part| {
                        matches!(
                            part,
                            Component::Prefix(_) | Component::RootDir | Component::ParentDir
                        )
                    })
                {
                    return Err(SkillError::invalid(
                        "Additional skill directories must be workspace-relative paths without '..'.",
                    ));
                }
                let candidate = workspace.join(root);
                if candidate.try_exists()? && !candidate.canonicalize()?.starts_with(&workspace) {
                    return Err(SkillError::invalid(format!(
                        "Additional skill directory '{}' resolves outside the workspace.",
                        root.display()
                    )));
                }
            }
        }
        Ok(self
            .with_additional_roots(settings.additional_roots)
            .with_disabled_names(settings.disabled))
    }

    pub fn with_read_filter(mut self, filter: ReadFilter) -> Self {
        self.read_filter = Some(filter);
        self
    }

    /// Copy only the catalog identity required by a native worker. Resolved
    /// roots preserve host discovery when the worker has a private HOME.
    pub fn worker_snapshot(&self) -> crate::worker::SkillManagerSnapshot {
        crate::worker::SkillManagerSnapshot {
            workspace: self.workspace.clone(),
            global_root: self.global_root.clone(),
            roots: self.roots(),
            declared: self.declared.as_ref().clone(),
            disabled_names: self.disabled_names.clone(),
        }
    }

    pub fn from_worker_snapshot(snapshot: crate::worker::SkillManagerSnapshot) -> Self {
        let mut manager = Self::new(snapshot.workspace, snapshot.global_root)
            .with_declared_skills(snapshot.declared)
            .with_disabled_names(snapshot.disabled_names);
        manager.resolved_roots = Some(snapshot.roots);
        manager
    }

    pub(crate) fn with_worker_cache(mut self, path: &Path, scope: &str) -> Self {
        self.discovery_cache = Arc::new(Mutex::new(DiscoveryCache::load(path, scope)));
        self
    }

    pub(crate) fn save_worker_cache(&self, path: &Path) {
        if let Ok(mut cache) = self.discovery_cache.lock() {
            cache.save(path);
        }
    }

    pub fn managed_root(&self, scope: SkillScope) -> PathBuf {
        match scope {
            SkillScope::Global => self.global_root.clone(),
            SkillScope::Workspace => self.workspace.join(".agena/skills"),
        }
    }

    pub fn roots(&self) -> Vec<SkillRoot> {
        if let Some(roots) = &self.resolved_roots {
            return roots.clone();
        }
        if self.instance_only {
            return vec![SkillRoot {
                path: self.global_root.to_string_lossy().into_owned(),
                scope: SkillScope::Global,
                editable: true,
            }];
        }
        let mut roots = default_roots(Some(&self.workspace), &self.global_root);
        let insert_at = roots.len().saturating_sub(1);
        for (offset, root) in self.additional_roots.iter().enumerate() {
            roots.insert(
                insert_at + offset,
                SkillRoot {
                    path: self.workspace.join(root).to_string_lossy().into_owned(),
                    scope: SkillScope::Workspace,
                    editable: false,
                },
            );
        }
        let mut seen = BTreeSet::new();
        roots.reverse();
        roots.retain(|root| seen.insert(root.path.clone()));
        roots.reverse();
        roots
    }

    fn allowed(&self, path: &Path) -> bool {
        self.read_filter.as_ref().is_none_or(|filter| filter(path))
    }

    /// Resolve an opaque identity using directory metadata only. The caller can
    /// authorize the returned path before any document content is read.
    pub fn resolve_path(&self, id: &str) -> Result<PathBuf> {
        if let Some(declared) = self.declared.iter().find(|entry| declared_id(entry) == id) {
            return Ok(PathBuf::from(declared_path(declared)));
        }
        let mut lookup = self.clone();
        lookup.read_filter = None;
        let (entries, _) = lookup.scan_paths();
        entries
            .into_iter()
            .find(|(path, _)| path_id(path) == id)
            .map(|(path, _)| path)
            .ok_or_else(|| SkillError::new(SkillErrorKind::NotFound, "Skill does not exist"))
    }

    pub fn list(&self) -> Result<SkillCatalog> {
        self.catalog(true)
    }

    /// Browse names and diagnostics without walking every package's resources.
    /// Filesystem revisions are computed when a caller opens a package.
    pub fn discover(&self) -> Result<SkillCatalog> {
        self.catalog(false)
    }

    fn catalog(&self, full: bool) -> Result<SkillCatalog> {
        let (paths, mut diagnostics) = self.scan_paths();
        let mut declared = self.declared.iter().collect::<Vec<_>>();
        declared.sort_by(|left, right| {
            (&left.plugin_id, &left.name).cmp(&(&right.plugin_id, &right.name))
        });
        let mut skills = declared
            .into_iter()
            .map(|entry| {
                let mut summary = declared_summary(entry);
                summary.enabled = !self.disabled_by_name(&summary.name);
                summary
            })
            .collect::<Vec<_>>();
        for (path, root) in paths {
            match self.inspect_package(&path, &root, full) {
                Ok(package) if full => skills.push(package.finish()?.summary),
                Ok(package) => skills.push(package.summary),
                Err(error) => diagnostics.push(SkillDiagnostic {
                    path: path.to_string_lossy().into_owned(),
                    message: error.message,
                }),
            }
        }
        let mut effective = BTreeMap::<String, usize>::new();
        for index in 0..skills.len() {
            if !skills[index].enabled || !skills[index].valid {
                continue;
            }
            let name = skills[index].name.clone();
            if let Some(previous) = effective.insert(name, index) {
                skills[previous].shadowed = true;
            }
        }
        skills.sort_by(|left, right| (&left.name, &left.path).cmp(&(&right.name, &right.path)));
        Ok(SkillCatalog {
            skills,
            diagnostics,
            roots: self.roots(),
        })
    }

    pub fn get(&self, id: &str) -> Result<SkillDetail> {
        let path = self.resolve_path(id)?;
        self.get_for_client(id, &path)
    }

    fn get_for_client(&self, id: &str, path: &Path) -> Result<SkillDetail> {
        let mut detail = self.get_resolved(id, path)?;
        detail.summary.shadowed = self.is_shadowed(&detail.summary);
        Ok(detail)
    }

    /// Open the identity already resolved and authorized by the caller.
    pub fn get_resolved(&self, id: &str, path: &Path) -> Result<SkillDetail> {
        if let Some(declared) = self.declared.iter().find(|entry| declared_id(entry) == id) {
            if path != Path::new(&declared_path(declared)) {
                return Err(SkillError::invalid("Resolved skill identity changed"));
            }
            let mut detail = declared_detail(declared);
            detail.summary.enabled = !self.disabled_by_name(&detail.summary.name);
            return Ok(detail);
        }
        let root = self.resolved_root(id, path)?;
        self.inspect_package(path, &root, true)?.finish()
    }

    pub fn create(&self, scope: SkillScope, document: &str) -> Result<SkillDetail> {
        let metadata = require_valid(document, None)?;
        let _guard = mutation_guard()?;
        let root = self.ensure_root(scope)?;
        let destination = root.join(&metadata.name);
        if std::fs::symlink_metadata(&destination).is_ok() {
            return Err(SkillError::conflict(format!(
                "Skill '{}' already exists in this scope",
                metadata.name
            )));
        }
        let stage = tempfile::Builder::new()
            .prefix(".agena-skill-stage-")
            .tempdir_in(&root)?;
        let staged = stage.path().join(&metadata.name);
        std::fs::create_dir(&staged)?;
        atomic_write(&staged.join("SKILL.md"), document.as_bytes())?;
        write_state(&staged, &PackageState::default())?;
        std::fs::rename(&staged, &destination)?;
        let path = destination.join("SKILL.md");
        self.get_for_client(&path_id(&path), &path)
    }

    pub fn update(
        &self,
        id: &str,
        document: &str,
        expected_revision: Option<&str>,
    ) -> Result<SkillDetail> {
        let _guard = mutation_guard()?;
        let (detail, resource_lock) = self.editable_detail(id)?;
        check_revision(&detail.summary.revision, expected_revision)?;
        let path = PathBuf::from(&detail.summary.path);
        require_valid(document, directory_name(&path))?;
        atomic_write(&path, document.as_bytes())?;
        drop(resource_lock);
        self.get_for_client(id, &path)
    }

    pub fn remove(&self, id: &str, expected_revision: Option<&str>) -> Result<SkillSummary> {
        let _guard = mutation_guard()?;
        let (detail, resource_lock) = self.editable_detail(id)?;
        check_revision(&detail.summary.revision, expected_revision)?;
        let path = PathBuf::from(&detail.summary.path);
        let directory = path
            .parent()
            .ok_or_else(|| SkillError::invalid("Skill has no directory"))?;
        let root = self.ensure_root(detail.summary.scope)?;
        let trash = tempfile::Builder::new()
            .prefix(".agena-skill-trash-")
            .tempdir_in(root)?;
        let removed = trash.path().join("package");
        std::fs::rename(directory, &removed)?;
        drop(resource_lock);
        // The rename is the removal commit point. TempDir owns the entire
        // package, including supporting files, after the visible entry is gone.
        trash.close().map_err(|error| {
            SkillError::new(
                SkillErrorKind::Io,
                format!("Skill was removed, but temporary package cleanup failed: {error}"),
            )
        })?;
        Ok(detail.summary)
    }

    pub fn set_enabled(
        &self,
        id: &str,
        enabled: bool,
        expected_revision: Option<&str>,
    ) -> Result<SkillDetail> {
        let _guard = mutation_guard()?;
        let (detail, resource_lock) = self.editable_detail(id)?;
        check_revision(&detail.summary.revision, expected_revision)?;
        let path = PathBuf::from(&detail.summary.path);
        let directory = path
            .parent()
            .ok_or_else(|| SkillError::invalid("Skill has no directory"))?;
        let mut state = self.load_state(directory)?;
        state.enabled = enabled;
        state.revision = state.revision.saturating_add(1);
        write_state(directory, &state)?;
        drop(resource_lock);
        self.get_for_client(id, &path)
    }

    pub fn read_resource(&self, id: &str, path: &str) -> Result<SkillResource> {
        self.read_resource_resolved(id, &self.resolve_path(id)?, path)
    }

    /// Read a single authorized resource without opening or parsing SKILL.md
    /// or scanning the package inventory.
    pub fn read_resource_resolved(
        &self,
        id: &str,
        document: &Path,
        path: &str,
    ) -> Result<SkillResource> {
        if document.to_string_lossy().starts_with("plugin://") {
            return Err(SkillError::new(
                SkillErrorKind::ReadOnly,
                "Plugin-declared skills have no filesystem resources",
            ));
        }
        let skill_root = self.resolved_root(id, document)?;
        let relative = resource_path(path)?;
        let root = document
            .parent()
            .ok_or_else(|| SkillError::invalid("Skill has no directory"))?;
        let view = |pending: Option<&resource_transaction::ResourceTransaction>| {
            let pending = pending.filter(|pending| pending.relative() == relative);
            let candidate = checked_resource(root, &relative, pending.is_some())?;
            let unavailable =
                || SkillError::new(SkillErrorKind::NotFound, "Skill resource is not available");
            if !self.allowed(&candidate) {
                return Err(unavailable());
            }
            let path = match pending {
                Some(journal) => journal.original().ok_or_else(unavailable)?,
                None => candidate,
            };
            let content = read_text(&path, MAX_DOCUMENT_BYTES)?;
            Ok(SkillResource {
                path: relative.clone(),
                revision: hash_bytes(content.as_bytes()),
                content,
            })
        };
        if skill_root.editable && root.parent() == Some(Path::new(&skill_root.path)) {
            resource_transaction::read(root, view)
        } else {
            view(None)
        }
    }

    /// An empty expected revision means create-only, preventing a new file
    /// dialog from overwriting a file created by another client.
    pub fn write_resource(
        &self,
        id: &str,
        path: &str,
        content: &str,
        expected_revision: Option<&str>,
    ) -> Result<SkillResource> {
        if content.len() > MAX_DOCUMENT_BYTES {
            return Err(SkillError::too_large(
                "Edited resources cannot exceed 1 MiB",
            ));
        }
        let relative = resource_path(path)?;
        let _guard = mutation_guard()?;
        let (package, _resource_lock) = self.editable_package(id)?;
        let root = filesystem_directory(&package.summary)?;
        let candidate = checked_resource(&root, &relative, true)?;
        let previous = match std::fs::symlink_metadata(&candidate) {
            Ok(metadata) => {
                if expected_revision == Some("") {
                    return Err(SkillError::conflict(
                        "Resource already exists; open it before editing",
                    ));
                }
                if !self.allowed(&candidate) {
                    return Err(SkillError::new(
                        SkillErrorKind::ReadOnly,
                        "Resource is not readable",
                    ));
                }
                let old = read_text(&candidate, MAX_DOCUMENT_BYTES)?;
                check_revision(&hash_bytes(old.as_bytes()), expected_revision)?;
                Some(metadata.len())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if expected_revision.is_some_and(|revision| !revision.is_empty()) {
                    return Err(SkillError::conflict(
                        "Resource was removed after it was opened",
                    ));
                }
                None
            }
            Err(error) => return Err(error.into()),
        };
        let total = package
            .inventory
            .files
            .iter()
            .map(|(file, _)| file.size)
            .sum::<u64>();
        if total
            .saturating_sub(previous.unwrap_or(0))
            .saturating_add(content.len() as u64)
            > MAX_PACKAGE_BYTES as u64
        {
            return Err(SkillError::too_large("Skill package exceeds 128 MiB"));
        }
        let mut next_state = self.load_state(&root)?;
        next_state.enabled = package.summary.enabled;
        next_state.revision = next_resource_revision(next_state.revision)?;
        let state_path = root.join(STATE_FILE);
        let state = stage_file(&state_path, &state_bytes(&next_state)?)?;
        let parent = candidate
            .parent()
            .ok_or_else(|| SkillError::invalid("Resource has no parent"))?;
        std::fs::create_dir_all(parent)?;
        ensure_contained_directory(&root, parent)?;
        let staged = stage_file(&candidate, content.as_bytes())?;
        commit_resource(
            &root,
            &candidate,
            previous.is_some(),
            Some(staged),
            state,
            next_state.revision,
            persist,
        )?;
        Ok(SkillResource {
            path: relative,
            content: content.into(),
            revision: hash_bytes(content.as_bytes()),
        })
    }

    pub fn remove_resource(
        &self,
        id: &str,
        path: &str,
        expected_revision: Option<&str>,
    ) -> Result<SkillDetail> {
        let relative = resource_path(path)?;
        let _guard = mutation_guard()?;
        let (mut package, _resource_lock) = self.editable_package(id)?;
        let root = filesystem_directory(&package.summary)?;
        let candidate = checked_resource(&root, &relative, false)?;
        if !self.allowed(&candidate) {
            return Err(SkillError::new(
                SkillErrorKind::ReadOnly,
                "Resource is not readable",
            ));
        }
        // A package revision covers the resource inventory and lets clients
        // delete binary or oversized resources without reading them as text.
        // Older callers can continue to use a resource's content revision.
        if expected_revision != Some(package.revision()?.as_str()) {
            let bytes = read_file(&candidate, MAX_PACKAGE_BYTES)?;
            check_revision(&hash_bytes(&bytes), expected_revision)?;
        }
        package.state = self.load_state(&root)?;
        package.state.enabled = package.summary.enabled;
        package.state.revision = next_resource_revision(package.state.revision)?;
        let next_revision = package.state.revision;
        let state_path = root.join(STATE_FILE);
        let state = stage_file(&state_path, &state_bytes(&package.state)?)?;
        package
            .inventory
            .files
            .retain(|(file, _)| file.path != relative);
        let mut receipt = package.finish()?;
        receipt.summary.shadowed = self.is_shadowed(&receipt.summary);
        commit_resource(&root, &candidate, true, None, state, next_revision, persist)?;
        Ok(receipt)
    }

    pub fn preview_install(
        &self,
        source: &SkillImport,
        scope: SkillScope,
    ) -> Result<SkillInstallPreview> {
        Ok(self.preview_destination(source.preview(), scope))
    }

    /// Add destination conflicts to a preview that was built from an immutable import.
    pub fn preview_destination(
        &self,
        mut preview: SkillInstallPreview,
        scope: SkillScope,
    ) -> SkillInstallPreview {
        let root = self.managed_root(scope);
        for candidate in &mut preview.candidates {
            candidate.conflict = crate::validate_name(&candidate.name).is_ok()
                && std::fs::symlink_metadata(root.join(&candidate.name)).is_ok();
        }
        preview
    }

    pub fn install(
        &self,
        import: &SkillImport,
        scope: SkillScope,
        selected: &[String],
        replace: bool,
        source: Option<SkillSource>,
    ) -> Result<SkillInstallResult> {
        let preview = import.preview();
        let candidates = preview.select(selected)?;
        let _guard = mutation_guard()?;
        let root = self.ensure_root(scope)?;
        let staging = tempfile::Builder::new()
            .prefix(".agena-skill-stage-")
            .tempdir_in(&root)?;
        let backups = tempfile::Builder::new()
            .prefix(".agena-skill-backup-")
            .tempdir_in(&root)?;
        let mut plans = Vec::new();
        for candidate in &candidates {
            let destination = root.join(&candidate.name);
            let mut enabled = true;
            if std::fs::symlink_metadata(&destination).is_ok() {
                if !replace {
                    return Err(SkillError::conflict(format!(
                        "Skill '{}' already exists; explicitly choose replace",
                        candidate.name
                    )));
                }
                ensure_package_directory(&root, &destination)?;
                let document = destination.join("SKILL.md");
                if !std::fs::symlink_metadata(&document)
                    .is_ok_and(|metadata| metadata.is_file() && !metadata.file_type().is_symlink())
                {
                    return Err(SkillError::conflict(format!(
                        "Destination '{}' is not an existing skill package",
                        candidate.name
                    )));
                }
                enabled = self.load_state(&destination)?.enabled;
            }
            let staged = staging.path().join(&candidate.name);
            std::fs::create_dir(&staged)?;
            let mut inventory = Inventory::default();
            let mut document = None;
            for (relative, file) in import.package_files(&candidate.path) {
                if relative == "SKILL.md" {
                    document = std::str::from_utf8(&file.content).ok();
                }
                let destination_file = join_relative(&staged, relative);
                if let Some(parent) = destination_file.parent() {
                    std::fs::create_dir_all(parent)?;
                }
                atomic_write(&destination_file, &file.content)?;
                #[cfg(unix)]
                if file.executable {
                    use std::os::unix::fs::PermissionsExt;
                    std::fs::set_permissions(
                        &destination_file,
                        std::fs::Permissions::from_mode(0o700),
                    )?;
                }
                inventory.add_file(relative.to_owned(), &std::fs::metadata(&destination_file)?);
            }
            let document = document
                .ok_or_else(|| SkillError::invalid("Selected package has no valid SKILL.md"))?;
            let mut provenance = source.clone();
            if let Some(provenance) = &mut provenance {
                provenance.revision = Some(preview.revision.clone());
                if candidate.path != "." {
                    provenance.subpath = Some(match provenance.subpath.take() {
                        Some(prefix) if !prefix.is_empty() => {
                            format!("{}/{}", prefix.trim_end_matches('/'), candidate.path)
                        }
                        _ => candidate.path.clone(),
                    });
                }
            }
            let state = PackageState {
                enabled,
                source: provenance,
                revision: 0,
            };
            write_state(&staged, &state)?;
            let path = destination.join("SKILL.md");
            let mut summary = SkillSummary {
                id: path_id(&path),
                name: candidate.name.clone(),
                description: candidate.description.clone(),
                scope,
                path: path.to_string_lossy().into_owned(),
                editable: true,
                enabled,
                valid: true,
                shadowed: false,
                revision: package_revision(document, &state, &inventory)?,
                source: state.source,
                diagnostics: Vec::new(),
                mcp: None,
            };
            summary.shadowed = self.is_shadowed(&summary);
            plans.push(InstallPlan {
                destination,
                staged,
                backup: backups.path().join(&candidate.name),
                summary,
                installed: false,
            });
        }
        if let Err(error) = commit_install(&mut plans) {
            // Never delete a backup when rollback could not restore it. The
            // retained recovery directory is excluded from discovery.
            let recovery = backups.keep();
            return Err(SkillError::new(
                error.kind,
                format!(
                    "{}; recovery directory: {}",
                    error.message,
                    recovery.display(),
                ),
            ));
        }
        Ok(SkillInstallResult {
            installed: plans.into_iter().map(|plan| plan.summary).collect(),
        })
    }

    fn is_shadowed(&self, summary: &SkillSummary) -> bool {
        if self.read_filter.is_some() || !summary.enabled || !summary.valid {
            return false;
        }
        let path = Path::new(&summary.path);
        let declared = summary.path.starts_with("plugin://");
        if declared
            && self
                .declared
                .iter()
                .any(|skill| skill.name == summary.name && declared_path(skill) > summary.path)
        {
            return true;
        }
        let roots = self.roots();
        let precedence = |root: &SkillRoot| roots.iter().position(|entry| entry == root);
        let original = self.root_for(path).ok().as_ref().and_then(precedence);
        self.scan_paths()
            .0
            .into_iter()
            .rev()
            .any(|(candidate, root)| {
                if !declared && (precedence(&root), candidate.as_path()) <= (original, path) {
                    return false;
                }
                self.inspect_package(&candidate, &root, false)
                    .is_ok_and(|package| {
                        package.summary.name == summary.name
                            && package.summary.enabled
                            && package.summary.valid
                            && self
                                .inspect_package(&candidate, &root, true)
                                .and_then(Package::finish)
                                .is_ok_and(|detail| detail.summary.valid)
                    })
            })
    }

    fn scan_paths(&self) -> (Vec<(PathBuf, SkillRoot)>, Vec<SkillDiagnostic>) {
        let mut paths = Vec::new();
        let mut diagnostics = Vec::new();
        let mut seen = BTreeSet::new();
        for root in self.roots() {
            let path = PathBuf::from(&root.path);
            if std::fs::symlink_metadata(&path)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound)
            {
                continue;
            }
            if !self.allowed(&path) {
                continue;
            }
            let mut scanner = Scan {
                manager: self,
                root: &root,
                remaining: MAX_PACKAGE_FILES,
                paths: Vec::new(),
                diagnostics: &mut diagnostics,
                limited: false,
            };
            scanner.directory(&path, 0);
            scanner
                .paths
                .sort_by(|(left, _), (right, _)| left.cmp(right));
            paths.extend(scanner.paths);
        }
        paths.reverse();
        paths.retain(|(path, _)| seen.insert(path.clone()));
        paths.reverse();
        (paths, diagnostics)
    }

    fn root_for(&self, path: &Path) -> Result<SkillRoot> {
        self.roots()
            .into_iter()
            .rev()
            .find(|root| path.starts_with(&root.path))
            .ok_or_else(|| SkillError::invalid("Skill path is outside configured roots"))
    }

    fn resolved_root(&self, id: &str, path: &Path) -> Result<SkillRoot> {
        if path
            .components()
            .any(|component| component == Component::ParentDir)
            || path.file_name().and_then(|name| name.to_str()) != Some("SKILL.md")
            || path_id(path) != id
            || !self.allowed(path)
        {
            return Err(SkillError::new(
                SkillErrorKind::NotFound,
                "Skill is not available",
            ));
        }
        let root = self.root_for(path)?;
        for parent in path.ancestors().skip(1) {
            let info = std::fs::symlink_metadata(parent)?;
            if !info.is_dir() || info.file_type().is_symlink() {
                return Err(SkillError::invalid("Resolved skill directory changed"));
            }
            if parent == Path::new(&root.path) {
                break;
            }
        }
        let info = std::fs::symlink_metadata(path)?;
        if !info.is_file() || info.file_type().is_symlink() {
            return Err(SkillError::invalid("SKILL.md must be a regular file"));
        }
        Ok(root)
    }

    fn document_header(&self, path: &Path, full: bool) -> (String, Header) {
        let stamp = Stamp::read(path);
        let cached = stamp
            .as_ref()
            .and_then(|stamp| self.discovery_cache.lock().ok()?.header(path, stamp));
        if !full && let Some(cached) = cached {
            return (String::new(), cached);
        }
        let document = match read_text(path, MAX_DOCUMENT_BYTES) {
            Ok(document) => document,
            Err(error) => {
                return (
                    String::new(),
                    Header {
                        metadata: None,
                        diagnostics: vec![error.message],
                    },
                );
            }
        };
        let unchanged = stamp.is_some() && stamp == Stamp::read(path);
        if unchanged && let Some(cached) = cached {
            return (document, cached);
        }
        let header = match crate::metadata::parse_parts(&document, directory_name(path)) {
            Ok((metadata, _, diagnostics)) => Header {
                metadata: Some(metadata),
                diagnostics,
            },
            Err(error) => Header {
                metadata: None,
                diagnostics: vec![error.message],
            },
        };
        if unchanged
            && let Some(stamp) = stamp
            && let Ok(mut cache) = self.discovery_cache.lock()
        {
            cache.cache_header(path.to_owned(), stamp, header.clone());
        }
        (document, header)
    }

    fn inspect_package(&self, path: &Path, root: &SkillRoot, full: bool) -> Result<Package> {
        if full
            && root.editable
            && let Some(directory) = path.parent()
            && directory.parent() == Some(Path::new(&root.path))
        {
            return resource_transaction::read(directory, |pending| {
                let mut package = self.inspect_package_inner(path, root, full)?;
                if let Some(pending) = pending
                    && self.allowed(&join_relative(directory, pending.relative()))
                {
                    package
                        .inventory
                        .files
                        .retain(|(file, _)| file.path != pending.relative());
                    if let Some(original) = pending.original() {
                        let metadata = std::fs::symlink_metadata(original)?;
                        if !metadata.is_file() {
                            return Err(SkillError::invalid(
                                "Skill resource backup is not a regular file",
                            ));
                        }
                        package
                            .inventory
                            .add_file(pending.relative().into(), &metadata);
                        package
                            .inventory
                            .files
                            .sort_by(|(left, _), (right, _)| left.path.cmp(&right.path));
                    }
                }
                Ok(package)
            });
        }
        self.inspect_package_inner(path, root, full)
    }

    fn inspect_package_inner(&self, path: &Path, root: &SkillRoot, full: bool) -> Result<Package> {
        if !self.allowed(path) {
            return Err(SkillError::new(
                SkillErrorKind::NotFound,
                "Skill is not available",
            ));
        }
        let (
            document,
            Header {
                metadata,
                mut diagnostics,
            },
        ) = self.document_header(path, full);
        let parent = path
            .parent()
            .ok_or_else(|| SkillError::invalid("Skill path has no parent"))?;
        let metadata_path = parent.join(STATE_FILE);
        let state_readable = self.allowed(&metadata_path);
        let explicit_state = state_readable && std::fs::symlink_metadata(&metadata_path).is_ok();
        let state = if state_readable {
            read_state(&metadata_path).unwrap_or_else(|error| {
                diagnostics.push(format!("Invalid Agena skill state: {error}"));
                PackageState {
                    enabled: false,
                    ..Default::default()
                }
            })
        } else {
            PackageState {
                enabled: false,
                ..Default::default()
            }
        };
        let editable = root.editable
            && parent.parent() == Some(Path::new(&root.path))
            && ensure_package_directory(Path::new(&root.path), parent).is_ok();
        let name = metadata
            .as_ref()
            .map(|metadata| metadata.name.clone())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| directory_name(path).unwrap_or("invalid-skill").into());
        let description = metadata
            .as_ref()
            .map(|metadata| metadata.description.clone())
            .unwrap_or_default();
        let enabled = state_readable
            && if explicit_state {
                state.enabled
            } else {
                !self.disabled_by_name(&name)
            };
        let inventory = if full {
            inventory(self, parent)
        } else {
            Inventory::default()
        };
        Ok(Package {
            summary: SkillSummary {
                id: path_id(path),
                name,
                description,
                scope: root.scope,
                path: path.to_string_lossy().into_owned(),
                editable,
                enabled,
                valid: metadata.is_some() && diagnostics.is_empty(),
                shadowed: false,
                revision: String::new(),
                source: state.source.clone(),
                diagnostics,
                mcp: None,
            },
            document,
            metadata,
            state,
            inventory,
        })
    }

    fn editable_detail(&self, id: &str) -> Result<(SkillDetail, std::fs::File)> {
        let (package, lock) = self.editable_package(id)?;
        let mut detail = package.finish()?;
        detail.summary.shadowed = self.is_shadowed(&detail.summary);
        Ok((detail, lock))
    }

    fn editable_package(&self, id: &str) -> Result<(Package, std::fs::File)> {
        let path = self.resolve_path(id)?;
        if path.to_string_lossy().starts_with("plugin://") {
            return Err(read_only_skill());
        }
        let root = self.resolved_root(id, &path)?;
        let directory = path
            .parent()
            .ok_or_else(|| SkillError::invalid("Skill has no directory"))?;
        if !root.editable || directory.parent() != Some(Path::new(&root.path)) {
            return Err(read_only_skill());
        }
        ensure_package_directory(&self.managed_root(root.scope), directory)?;
        let lock = resource_transaction::lock_for_write(directory)?;
        resource_transaction::recover(directory)?;
        let package = self.inspect_package_inner(&path, &root, true)?;
        Ok((package, lock))
    }

    fn ensure_root(&self, scope: SkillScope) -> Result<PathBuf> {
        let path = self.managed_root(scope);
        // Validate existing path components before mkdir: creating a directory
        // through an outside symlink would already be an unintended mutation.
        reject_symlink_components(&path)?;
        std::fs::create_dir_all(&path)?;
        let canonical = path.canonicalize()?;
        if scope == SkillScope::Workspace {
            let workspace = self.workspace.canonicalize()?;
            if !canonical.starts_with(workspace) {
                return Err(SkillError::invalid(
                    "Workspace skill root escapes the workspace",
                ));
            }
        }
        Ok(path)
    }

    fn disabled_by_name(&self, name: &str) -> bool {
        self.disabled_names
            .iter()
            .any(|disabled| disabled.trim().eq_ignore_ascii_case(name))
    }

    fn load_state(&self, directory: &Path) -> Result<PackageState> {
        let path = directory.join(STATE_FILE);
        if !self.allowed(&path) {
            return Err(SkillError::new(
                SkillErrorKind::ReadOnly,
                "Skill state is not readable",
            ));
        }
        read_state(&path)
    }
}

/// Keep the host's mutation gate alive while an isolated process performs a
/// mutation. Settings clients and direct callers use this same gate.
pub fn with_mutation_lock<T>(operation: impl FnOnce() -> T) -> Result<T> {
    let _guard = mutation_guard()?;
    Ok(operation())
}

fn mutation_guard() -> Result<std::sync::MutexGuard<'static, ()>> {
    MUTATIONS
        .lock()
        .map_err(|_| SkillError::new(SkillErrorKind::Io, "Skill mutation lock is poisoned"))
}

fn directory_name(path: &Path) -> Option<&str> {
    path.parent()?.file_name()?.to_str()
}

fn path_id(path: &Path) -> String {
    format!("skill-{}", hash_bytes(path.to_string_lossy().as_bytes()))
}

fn hash_bytes(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}

fn require_valid(document: &str, name: Option<&str>) -> Result<SkillMetadata> {
    let validation = validate_document(document, name);
    if !validation.valid {
        return Err(SkillError::invalid(validation.errors.join("; ")));
    }
    validation
        .metadata
        .ok_or_else(|| SkillError::invalid("Skill metadata is missing"))
}

fn check_revision(actual: &str, expected: Option<&str>) -> Result<()> {
    if expected.is_some_and(|expected| expected != actual) {
        return Err(SkillError::conflict(
            "Skill changed after it was opened; reload before saving",
        ));
    }
    Ok(())
}

fn read_file(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let metadata = std::fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink() || !metadata.is_file() {
        return Err(SkillError::invalid(
            "Skill files must be regular files, not links",
        ));
    }
    if metadata.len() > limit as u64 {
        return Err(SkillError::too_large(format!(
            "'{}' exceeds the {limit} byte limit",
            path.display()
        )));
    }
    let mut file = std::fs::File::open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file()
        || opened.len() != metadata.len()
        || opened.modified().ok() != metadata.modified().ok()
    {
        return Err(SkillError::conflict("Skill file changed while opening it"));
    }
    let content = read_bounded(&mut file, limit)?;
    let after = file.metadata()?;
    if content.len() as u64 != after.len()
        || opened.len() != after.len()
        || opened.modified().ok() != after.modified().ok()
    {
        return Err(SkillError::conflict("Skill file changed while reading it"));
    }
    Ok(content)
}

fn read_text(path: &Path, limit: usize) -> Result<String> {
    String::from_utf8(read_file(path, limit)?)
        .map_err(|_| SkillError::invalid("Skill resource is not UTF-8 text"))
}

fn read_state(path: &Path) -> Result<PackageState> {
    match std::fs::symlink_metadata(path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(PackageState::default()),
        Err(error) => Err(error.into()),
        Ok(_) => serde_json::from_slice(&read_file(path, MAX_DOCUMENT_BYTES)?)
            .map_err(|error| SkillError::invalid(format!("Invalid package state: {error}"))),
    }
}

fn state_bytes(state: &PackageState) -> Result<Vec<u8>> {
    serde_json::to_vec_pretty(state).map_err(|error| SkillError::invalid(error.to_string()))
}

fn next_resource_revision(revision: u64) -> Result<u64> {
    revision
        .checked_add(1)
        .ok_or_else(|| SkillError::conflict("Skill resource revision exhausted"))
}

fn write_state(directory: &Path, state: &PackageState) -> Result<()> {
    atomic_write(&directory.join(STATE_FILE), &state_bytes(state)?)
}

fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    persist(stage_file(path, bytes)?, path)
}

fn stage_file(path: &Path, bytes: &[u8]) -> Result<tempfile::NamedTempFile> {
    let parent = path
        .parent()
        .ok_or_else(|| SkillError::invalid("File has no parent directory"))?;
    let mut temporary = tempfile::Builder::new()
        .prefix(".agena-skill-stage-file-")
        .tempfile_in(parent)?;
    temporary.write_all(bytes)?;
    if let Ok(metadata) = std::fs::symlink_metadata(path)
        && metadata.is_file()
        && !metadata.file_type().is_symlink()
    {
        temporary
            .as_file_mut()
            .set_permissions(metadata.permissions())?;
    }
    temporary.as_file_mut().sync_all()?;
    Ok(temporary)
}

fn persist(temporary: tempfile::NamedTempFile, path: &Path) -> Result<()> {
    temporary
        .persist(path)
        .map(|_| ())
        .map_err(|error| error.error.into())
}

fn read_only_skill() -> SkillError {
    SkillError::new(
        SkillErrorKind::ReadOnly,
        "This skill is read-only; install a copy into Global or Workspace to edit it",
    )
}

fn reject_symlink_components(path: &Path) -> Result<()> {
    let mut current = PathBuf::new();
    for component in path.components() {
        if matches!(component, std::path::Component::ParentDir) {
            return Err(SkillError::invalid("Skill paths cannot contain '..'"));
        }
        current.push(component.as_os_str());
        match std::fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(SkillError::invalid(format!(
                    "Skill path contains a symbolic link: {}",
                    current.display()
                )));
            }
            Ok(metadata) if !metadata.is_dir() => {
                return Err(SkillError::invalid("Skill directory path contains a file"));
            }
            Ok(_) => (),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => (),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

fn ensure_contained_directory(root: &Path, directory: &Path) -> Result<()> {
    if !directory.starts_with(root) {
        return Err(SkillError::invalid("Skill directory escapes its package"));
    }
    reject_symlink_components(directory)?;
    if !directory.canonicalize()?.starts_with(root.canonicalize()?) {
        return Err(SkillError::invalid(
            "Skill directory resolves outside its package",
        ));
    }
    Ok(())
}

fn ensure_package_directory(root: &Path, directory: &Path) -> Result<()> {
    ensure_contained_directory(root, directory)?;
    if directory.parent() != Some(root) {
        return Err(SkillError::new(
            SkillErrorKind::ReadOnly,
            "Only direct children of managed skill roots can be modified",
        ));
    }
    Ok(())
}

fn filesystem_directory(summary: &SkillSummary) -> Result<PathBuf> {
    if summary.path.starts_with("plugin://") {
        return Err(SkillError::new(
            SkillErrorKind::ReadOnly,
            "Plugin-declared skills have no filesystem resources",
        ));
    }
    Path::new(&summary.path)
        .parent()
        .map(Path::to_path_buf)
        .ok_or_else(|| SkillError::invalid("Skill has no directory"))
}

fn resource_path(path: &str) -> Result<String> {
    let path = safe_relative(path)?;
    if path == "SKILL.md" || ignored_path(&path) {
        return Err(SkillError::invalid(
            "Use the skill document editor for SKILL.md; internal package files are not editable resources",
        ));
    }
    Ok(path)
}

/// Compute the resource target for authorization using the same path rules as
/// package reads and mutations.
pub fn resource_target(document: &Path, relative: &str) -> Result<PathBuf> {
    if document.to_string_lossy().starts_with("plugin://") {
        return Err(SkillError::new(
            SkillErrorKind::ReadOnly,
            "Plugin-declared skills have no filesystem resources",
        ));
    }
    let directory = document
        .parent()
        .ok_or_else(|| SkillError::invalid("Skill has no directory"))?;
    Ok(join_relative(directory, &resource_path(relative)?))
}

fn checked_resource(root: &Path, relative: &str, allow_missing: bool) -> Result<PathBuf> {
    let candidate = join_relative(root, relative);
    let parent = candidate
        .parent()
        .ok_or_else(|| SkillError::invalid("Resource has no parent"))?;
    reject_symlink_components(parent)?;
    match std::fs::symlink_metadata(&candidate) {
        Ok(metadata) if metadata.file_type().is_symlink() || !metadata.is_file() => {
            Err(SkillError::invalid("Resource must be a regular file"))
        }
        Ok(_) => {
            if !candidate.canonicalize()?.starts_with(root.canonicalize()?) {
                return Err(SkillError::invalid("Resource resolves outside its skill"));
            }
            Ok(candidate)
        }
        Err(error) if allow_missing && error.kind() == std::io::ErrorKind::NotFound => {
            Ok(candidate)
        }
        Err(error) => Err(error.into()),
    }
}

struct Scan<'a> {
    manager: &'a SkillManager,
    root: &'a SkillRoot,
    remaining: usize,
    paths: Vec<(PathBuf, SkillRoot)>,
    diagnostics: &'a mut Vec<SkillDiagnostic>,
    limited: bool,
}

impl Scan<'_> {
    fn diagnostic(&mut self, path: &Path, message: String) {
        self.diagnostics.push(SkillDiagnostic {
            path: path.to_string_lossy().into_owned(),
            message,
        });
    }

    fn directory(&mut self, directory: &Path, depth: usize) {
        if depth > MAX_PACKAGE_DEPTH || self.limited || !self.manager.allowed(directory) {
            return;
        }
        let metadata = match std::fs::symlink_metadata(directory) {
            Ok(metadata) if metadata.is_dir() && !metadata.file_type().is_symlink() => metadata,
            Ok(_) => return,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return,
            Err(error) => {
                self.diagnostic(directory, error.to_string());
                return;
            }
        };
        let stamp = Stamp::new(&metadata);
        let cached = stamp.as_ref().and_then(|stamp| {
            self.manager
                .discovery_cache
                .lock()
                .ok()?
                .directory(directory, stamp)
        });
        let (children, limited) = if let Some(cached) = cached {
            let limited = cached.count > self.remaining;
            (cached, limited)
        } else {
            let Some((entries, limited, cacheable)) = self.enumerate(directory) else {
                return;
            };
            if cacheable
                && let Some(stamp) = stamp
                && std::fs::symlink_metadata(directory)
                    .ok()
                    .as_ref()
                    .and_then(Stamp::new)
                    == Some(stamp.clone())
                && let Ok(mut cache) = self.manager.discovery_cache.lock()
            {
                cache.cache_directory(directory.to_owned(), stamp, entries.clone());
            }
            (entries, limited)
        };
        let limit = self.remaining;
        self.remaining = self.remaining.saturating_sub(children.count);
        // A large directory cannot consume more than the remaining budget.
        for (name, kind) in children.children.into_iter().take(limit) {
            let path = directory.join(&name);
            if !self.manager.allowed(&path) {
                continue;
            }
            match kind {
                Kind::Directory => self.directory(&path, depth + 1),
                Kind::File if name == "SKILL.md" => self.paths.push((path, self.root.clone())),
                Kind::File => {}
            }
        }
        if limited && !self.limited {
            self.diagnostics.push(SkillDiagnostic {
                path: self.root.path.clone(),
                message: "Skill discovery stopped after 10,000 entries".into(),
            });
            self.limited = true;
        }
    }

    fn enumerate(&mut self, directory: &Path) -> Option<(Directory, bool, bool)> {
        let children = match std::fs::read_dir(directory) {
            Ok(children) => children,
            Err(error) => {
                self.diagnostic(directory, error.to_string());
                return None;
            }
        };
        let mut result = Directory {
            children: Vec::new(),
            count: 0,
        };
        let mut cacheable = true;
        for child in children {
            if result.count == self.remaining {
                return Some((result, true, false));
            }
            result.count += 1;
            let child = match child {
                Ok(child) => child,
                Err(error) => {
                    self.diagnostic(directory, error.to_string());
                    cacheable = false;
                    continue;
                }
            };
            let Ok(name) = child.file_name().into_string() else {
                continue;
            };
            if ignored_path(&name) || name.starts_with(".agena-skill-") {
                continue;
            }
            match child.file_type() {
                Ok(kind) if kind.is_dir() => result.children.push((name, Kind::Directory)),
                Ok(kind) if kind.is_file() && name == "SKILL.md" => {
                    result.children.push((name, Kind::File))
                }
                Err(_) => cacheable = false,
                _ => {}
            }
        }
        Some((result, false, cacheable))
    }
}

#[derive(Default)]
struct Inventory {
    files: Vec<(SkillFile, Option<u128>)>,
    diagnostics: Vec<String>,
}

impl Inventory {
    fn add_file(&mut self, path: String, metadata: &std::fs::Metadata) {
        let mtime = metadata
            .modified()
            .ok()
            .and_then(|time| time.duration_since(UNIX_EPOCH).ok())
            .map(|time| time.as_nanos());
        self.files.push((
            SkillFile {
                path,
                size: metadata.len(),
            },
            mtime,
        ));
    }
}

struct Package {
    summary: SkillSummary,
    document: String,
    metadata: Option<SkillMetadata>,
    state: PackageState,
    inventory: Inventory,
}

impl Package {
    fn revision(&self) -> Result<String> {
        package_revision(&self.document, &self.state, &self.inventory)
    }

    fn finish(mut self) -> Result<SkillDetail> {
        self.summary.revision = self.revision()?;
        self.summary.diagnostics.extend(self.inventory.diagnostics);
        self.summary.valid &= self.summary.diagnostics.is_empty();
        Ok(SkillDetail {
            summary: self.summary,
            document: self.document,
            metadata: self.metadata,
            files: self
                .inventory
                .files
                .into_iter()
                .map(|(file, _)| file)
                .collect(),
        })
    }
}

fn package_revision(document: &str, state: &PackageState, inventory: &Inventory) -> Result<String> {
    let mut digest = Sha256::new();
    digest.update(document.as_bytes());
    digest
        .update(serde_json::to_vec(state).map_err(|error| SkillError::invalid(error.to_string()))?);
    for (file, modified) in &inventory.files {
        digest.update(file.path.as_bytes());
        digest.update(file.size.to_le_bytes());
        if let Some(modified) = modified {
            digest.update(modified.to_le_bytes());
        }
    }
    Ok(hex::encode(digest.finalize()))
}

fn inventory(manager: &SkillManager, root: &Path) -> Inventory {
    let mut out = Inventory::default();
    let mut stack = vec![(root.to_path_buf(), 0_usize)];
    let mut entries = 0_usize;
    while let Some((directory, depth)) = stack.pop() {
        if depth > MAX_PACKAGE_DEPTH {
            out.diagnostics
                .push("Skill package exceeds the directory depth limit".into());
            continue;
        }
        let children = match std::fs::read_dir(&directory) {
            Ok(children) => children,
            Err(error) => {
                out.diagnostics.push(error.to_string());
                continue;
            }
        };
        for child in children {
            entries += 1;
            if entries > MAX_PACKAGE_FILES {
                out.diagnostics
                    .push("Skill package exceeds 10,000 entries".into());
                out.files
                    .sort_by(|(left, _), (right, _)| left.path.cmp(&right.path));
                return out;
            }
            let child = match child {
                Ok(child) => child,
                Err(error) => {
                    out.diagnostics.push(error.to_string());
                    continue;
                }
            };
            let path = child.path();
            if !manager.allowed(&path) {
                continue;
            }
            let relative = match path
                .strip_prefix(root)
                .ok()
                .and_then(|path| path_string(path).ok())
            {
                Some(relative) => relative,
                None => {
                    out.diagnostics
                        .push("Skill contains an invalid file path".into());
                    continue;
                }
            };
            if ignored_path(&relative)
                || child
                    .file_name()
                    .to_string_lossy()
                    .starts_with(".agena-skill-")
            {
                continue;
            }
            let metadata = match std::fs::symlink_metadata(&path) {
                Ok(metadata) => metadata,
                Err(error) => {
                    out.diagnostics.push(error.to_string());
                    continue;
                }
            };
            if metadata.file_type().is_symlink() {
                out.diagnostics
                    .push(format!("Resource '{relative}' is a symbolic link"));
            } else if metadata.is_dir() {
                stack.push((path, depth + 1));
            } else if metadata.is_file() {
                out.add_file(relative, &metadata);
            } else {
                out.diagnostics
                    .push(format!("Resource '{relative}' is not a regular file"));
            }
        }
    }
    out.files
        .sort_by(|(left, _), (right, _)| left.path.cmp(&right.path));
    out
}

struct InstallPlan {
    destination: PathBuf,
    staged: PathBuf,
    backup: PathBuf,
    summary: SkillSummary,
    installed: bool,
}

fn commit_install(plans: &mut [InstallPlan]) -> Result<()> {
    for index in 0..plans.len() {
        let result = (|| -> std::io::Result<()> {
            let plan = &mut plans[index];
            if plan.destination.exists() {
                std::fs::rename(&plan.destination, &plan.backup)?;
            }
            std::fs::rename(&plan.staged, &plan.destination)?;
            plan.installed = true;
            Ok(())
        })();
        if let Err(error) = result {
            let mut rollback_errors = Vec::new();
            for plan in plans[..=index].iter_mut().rev() {
                if plan.installed
                    && let Err(error) = std::fs::remove_dir_all(&plan.destination)
                {
                    rollback_errors.push(error.to_string());
                    continue;
                }
                if plan.backup.exists()
                    && let Err(error) = std::fs::rename(&plan.backup, &plan.destination)
                {
                    rollback_errors.push(error.to_string());
                }
            }
            return Err(SkillError::new(
                SkillErrorKind::Io,
                if rollback_errors.is_empty() {
                    format!("Skill installation was rolled back: {error}")
                } else {
                    format!(
                        "Skill installation failed: {error}; rollback needs attention: {}",
                        rollback_errors.join("; ")
                    )
                },
            ));
        }
    }
    Ok(())
}

fn declared_path(skill: &DeclaredSkill) -> String {
    format!("plugin://{}/{}/SKILL.md", skill.plugin_id, skill.name)
}

fn declared_id(skill: &DeclaredSkill) -> String {
    format!(
        "declared-{}",
        hash_bytes(format!("{}\0{}", skill.plugin_id, skill.name).as_bytes())
    )
}

fn declared_document(skill: &DeclaredSkill) -> String {
    // JSON strings and arrays are valid YAML scalars and sequences.
    let name = serde_json::to_string(&skill.name).unwrap_or_default();
    let description = serde_json::to_string(&skill.description).unwrap_or_default();
    let aliases = serde_json::to_string(&skill.aliases).unwrap_or_default();
    format!(
        "---\nname: {name}\ndescription: {description}\naliases: {aliases}\n---\n{}",
        skill.instructions
    )
}

fn declared_summary(skill: &DeclaredSkill) -> SkillSummary {
    let document = declared_document(skill);
    SkillSummary {
        id: declared_id(skill),
        name: skill.name.clone(),
        description: skill.description.clone(),
        scope: SkillScope::Global,
        path: declared_path(skill),
        editable: false,
        enabled: true,
        // These declarations are validated by the plugin contract; filesystem
        // naming restrictions do not retroactively invalidate legacy aliases.
        valid: true,
        shadowed: false,
        revision: hash_bytes(document.as_bytes()),
        source: Some(SkillSource {
            kind: "plugin".into(),
            location: skill.plugin_id.clone(),
            reference: None,
            subpath: None,
            revision: Some(skill.version.clone()),
        }),
        diagnostics: Vec::new(),
        mcp: None,
    }
}

fn declared_detail(skill: &DeclaredSkill) -> SkillDetail {
    SkillDetail {
        summary: declared_summary(skill),
        document: declared_document(skill),
        metadata: Some(SkillMetadata {
            name: skill.name.clone(),
            description: skill.description.clone(),
            aliases: skill.aliases.clone(),
            ..Default::default()
        }),
        files: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn document(name: &str, description: &str) -> String {
        format!("---\nname: {name}\ndescription: {description}\n---\nInstructions\n")
    }

    fn fixture() -> (tempfile::TempDir, SkillManager) {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        let manager = SkillManager::new(root.join("workspace"), root.join("skills"))
            .with_instance_only_roots();
        (temporary, manager)
    }

    #[test]
    fn discovery_reuses_headers_and_observes_package_settings_and_manifest_changes() {
        let (_temporary, manager) = fixture();
        let directory = manager
            .managed_root(SkillScope::Global)
            .join("cached-skill");
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("SKILL.md");
        std::fs::write(&path, document("cached-skill", "First description")).unwrap();
        let initial = manager.discover().unwrap();
        assert_eq!(initial.skills[0].description, "First description");
        assert!(initial.skills[0].revision.is_empty());
        let stamp = Stamp::read(&path).unwrap();
        let next = SkillManager::new(manager.workspace.clone(), manager.global_root.clone())
            .with_instance_only_roots();
        assert!(Arc::ptr_eq(&manager.discovery_cache, &next.discovery_cache));
        assert!(
            next.discovery_cache
                .lock()
                .unwrap()
                .header(&path, &stamp)
                .is_some()
        );

        let restricted = next.clone().with_read_filter(Arc::new({
            let path = path.clone();
            move |candidate| candidate != path
        }));
        assert!(restricted.discover().unwrap().skills.is_empty());
        assert!(restricted.get(&initial.skills[0].id).is_err());

        std::fs::write(
            &path,
            document("cached-skill", "Revised, longer description"),
        )
        .unwrap();
        let preview = next
            .clone()
            .with_disabled_names(vec!["cached-skill".into()])
            .with_declared_skills(vec![DeclaredSkill {
                plugin_id: "example.skills".into(),
                version: "1".into(),
                name: "virtual-skill".into(),
                description: "First manifest".into(),
                instructions: "Instructions".into(),
                aliases: vec![],
            }]);
        let updated = preview.discover().unwrap();
        assert!(!updated.skills[0].enabled);
        assert_eq!(updated.skills[0].description, "Revised, longer description");
        assert_eq!(updated.skills[1].description, "First manifest");
        let mut declared = preview.declared.as_ref().clone();
        declared[0].version = "2".into();
        declared[0].description = "Updated manifest".into();
        let updated_manifest = preview.with_declared_skills(declared).discover().unwrap();
        assert_ne!(
            updated.skills[1].revision,
            updated_manifest.skills[1].revision
        );

        write_state(
            &directory,
            &PackageState {
                enabled: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(!next.discover().unwrap().skills[0].enabled);
        std::fs::remove_file(&path).unwrap();
        assert!(next.discover().unwrap().skills.is_empty());
    }

    #[test]
    fn resolved_resource_reads_neither_parse_the_document_nor_scan_other_paths() {
        let (_temporary, manager) = fixture();
        let root = manager.managed_root(SkillScope::Global).join("target");
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("SKILL.md");
        let resource = root.join("reference.txt");
        std::fs::write(&path, b"\xff invalid YAML").unwrap();
        std::fs::write(&resource, "resource content").unwrap();
        let checked_paths = Arc::new(Mutex::new(Vec::new()));
        let restricted = manager.clone().with_read_filter(Arc::new({
            let checked_paths = checked_paths.clone();
            move |path| {
                checked_paths.lock().unwrap().push(path.to_path_buf());
                true
            }
        }));
        let id = path_id(&path);
        let resolved = restricted.resolve_path(&id).unwrap();
        assert_eq!(resolved, path);
        assert_eq!(
            restricted
                .read_resource_resolved(&id, &resolved, "reference.txt")
                .unwrap()
                .content,
            "resource content"
        );
        assert_eq!(*checked_paths.lock().unwrap(), [path.clone(), resource]);
        assert!(
            manager
                .discovery_cache
                .lock()
                .unwrap()
                .header(&path, &Stamp::read(&path).unwrap())
                .is_none()
        );
    }

    #[test]
    fn failed_resource_publication_preserves_previous_contents_and_package_revision() {
        let (_temporary, manager) = fixture();
        let detail = manager
            .create(
                SkillScope::Global,
                &document("atomic-skill", "Atomic resources"),
            )
            .unwrap();
        let root = Path::new(&detail.summary.path).parent().unwrap();
        let candidate = root.join("reference.txt");
        manager
            .write_resource(&detail.summary.id, "reference.txt", "original", Some(""))
            .unwrap();
        let before = manager.get(&detail.summary.id).unwrap().summary.revision;
        let original_state = std::fs::read(root.join(STATE_FILE)).unwrap();

        // State publication fails after the resource change. Rollback must
        // preserve the original resource's inventory stamp.
        for replacement in [Some("replacement"), None] {
            let staged = replacement.map(|text| stage_file(&candidate, text.as_bytes()).unwrap());
            let mut next = read_state(&root.join(STATE_FILE)).unwrap();
            next.revision += 1;
            let state = stage_file(&root.join(STATE_FILE), &state_bytes(&next).unwrap()).unwrap();
            let error = commit_resource(
                root,
                &candidate,
                true,
                staged,
                state,
                next.revision,
                |_, _| {
                    Err(SkillError::new(
                        SkillErrorKind::Io,
                        "injected state publication failure",
                    ))
                },
            )
            .unwrap_err();
            assert_eq!(error.kind, SkillErrorKind::Io);
            assert_eq!(std::fs::read(&candidate).unwrap(), b"original");
            assert_eq!(
                std::fs::read(root.join(STATE_FILE)).unwrap(),
                original_state
            );
            assert_eq!(
                manager.get(&detail.summary.id).unwrap().summary.revision,
                before
            );
        }
        let committed = manager
            .remove_resource(&detail.summary.id, "reference.txt", Some(&before))
            .unwrap();
        let current = manager.get(&detail.summary.id).unwrap();
        assert_eq!(committed.summary.revision, current.summary.revision);
        assert_ne!(committed.summary.revision, before);
        assert_eq!(committed.files, current.files);
        assert!(!candidate.exists());
    }

    #[test]
    fn interrupted_resource_replacement_keeps_the_live_name_and_recovers_the_revision() {
        let (_temporary, manager) = fixture();
        let detail = manager
            .create(
                SkillScope::Global,
                &document("recoverable", "Recoverable resources"),
            )
            .unwrap();
        let id = detail.summary.id;
        let root = Path::new(&detail.summary.path).parent().unwrap();
        let relative = "reference.txt";
        let candidate = root.join(relative);
        let original = manager
            .write_resource(&id, relative, "original", Some(""))
            .unwrap();
        let before = manager.get(&id).unwrap();
        let state_path = root.join(STATE_FILE);

        {
            let _lock = resource_transaction::lock_for_write(root).unwrap();
            let revision = read_state(&state_path).unwrap().revision + 1;
            let staged = stage_file(&candidate, b"before interruption").unwrap();
            resource_transaction::ResourceTransaction::prepare(
                root,
                &candidate,
                true,
                Some(&staged),
                revision,
            )
            .unwrap();
            assert_eq!(
                std::fs::read(&candidate).unwrap(),
                b"original",
                "backing up preserves the live name"
            );
            persist(staged, &candidate).unwrap();
            assert_eq!(std::fs::read(&candidate).unwrap(), b"before interruption");
            // Stop after publishing the resource and before the state rename.
        }
        let view = manager.read_resource(&id, relative).unwrap();
        assert_eq!(view.content, "original");
        assert_eq!(view.revision, original.revision);
        assert_eq!(
            manager.get(&id).unwrap().summary.revision,
            before.summary.revision
        );
        manager
            .write_resource(
                &id,
                relative,
                "saved after recovery",
                Some(&original.revision),
            )
            .unwrap();
        assert!(!root.join(resource_transaction::JOURNAL).exists());
        assert_eq!(std::fs::read(&candidate).unwrap(), b"saved after recovery");

        {
            let _lock = resource_transaction::lock_for_write(root).unwrap();
            let mut next = read_state(&state_path).unwrap();
            next.revision += 1;
            let staged = stage_file(&candidate, b"committed").unwrap();
            resource_transaction::ResourceTransaction::prepare(
                root,
                &candidate,
                true,
                Some(&staged),
                next.revision,
            )
            .unwrap();
            persist(staged, &candidate).unwrap();
            write_state(root, &next).unwrap();
            // Stop after the commit and before removing the journal.
        }
        assert_eq!(
            manager.read_resource(&id, relative).unwrap().content,
            "committed"
        );
        let revision = manager.get(&id).unwrap().summary.revision;
        assert_ne!(revision, before.summary.revision);
        manager.set_enabled(&id, false, Some(&revision)).unwrap();
        assert!(!root.join(resource_transaction::JOURNAL).exists());
        assert_eq!(std::fs::read(candidate).unwrap(), b"committed");
    }
}
