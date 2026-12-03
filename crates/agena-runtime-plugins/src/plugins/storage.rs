//! Plugin substrate storage and secret backends.
//!
//! These are the host-side implementations that back the plugin SDK's
//! `storage_*` and `secret_*` `HostClient` methods. Both surfaces are scoped
//! for plugins while keeping private/plugin-owned data separate from
//! intentionally shared data.

use std::collections::BTreeMap;
use std::fs;
use std::io::{self, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use agena_plugin_sdk::PluginKey;
use agena_secret_store::{FileSecretStore, SecretStore, SecretStoreError};

use agena_plugin_host::sdk::host_api::{HostStorageScope, HostStorageVisibility};

#[derive(Debug, thiserror::Error)]
/// Error from plugin storage.
pub enum PluginStorageError {
    #[error("session-scoped storage requires a session id")]
    MissingSessionId,
    #[error("workspace-scoped storage requires a workspace root")]
    MissingWorkspaceRoot,
    #[error("namespace must not be empty")]
    EmptyNamespace,
    #[error("key must not be empty")]
    EmptyKey,
    #[error("storage io error: {0}")]
    Io(#[from] std::io::Error),
    #[error("storage data error: {0}")]
    Data(String),
    #[error("secret store unavailable: {0}")]
    SecretUnavailable(String),
    #[error("secret store error: {0}")]
    Secret(String),
}

impl PluginStorageError {
    fn data_error(context: impl AsRef<str>, error: &(dyn std::error::Error + 'static)) -> Self {
        Self::Data(agena_failure::diagnostic::format_error_chain_with_context(
            context, error,
        ))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Locator of a plugin storage record.
pub struct StorageLocator {
    pub scope: HostStorageScope,
    pub visibility: HostStorageVisibility,
    pub plugin_id: PluginKey,
    pub session_id: Option<i64>,
    pub workspace_root: Option<String>,
}

impl StorageLocator {
    pub fn new(
        scope: HostStorageScope,
        visibility: HostStorageVisibility,
        plugin_id: PluginKey,
        session_id: Option<i64>,
        workspace_root: Option<String>,
    ) -> Result<Self, PluginStorageError> {
        match scope {
            HostStorageScope::Session => {
                if session_id.is_none() {
                    return Err(PluginStorageError::MissingSessionId);
                }
            }
            HostStorageScope::Workspace => {
                if workspace_root
                    .as_deref()
                    .is_none_or(|value| value.trim().is_empty())
                {
                    return Err(PluginStorageError::MissingWorkspaceRoot);
                }
            }
            HostStorageScope::Global => {}
        }
        Ok(Self {
            scope,
            visibility,
            plugin_id,
            session_id,
            workspace_root,
        })
    }
}

#[derive(Debug, Clone, Default)]
/// A stored plugin record.
pub struct StoredRecord {
    pub namespace: String,
    pub key: String,
}

/// Storage available to plugins.
pub trait PluginStorage: Send + Sync {
    fn get(
        &self,
        locator: &StorageLocator,
        namespace: &str,
        key: &str,
    ) -> Result<Option<String>, PluginStorageError>;
    fn set(
        &self,
        locator: &StorageLocator,
        namespace: &str,
        key: &str,
        value: &str,
    ) -> Result<(), PluginStorageError>;
    fn delete(
        &self,
        locator: &StorageLocator,
        namespace: &str,
        key: &str,
    ) -> Result<(), PluginStorageError>;
    fn list(
        &self,
        locator: &StorageLocator,
        namespace: Option<&str>,
        prefix: Option<&str>,
    ) -> Result<Vec<StoredRecord>, PluginStorageError>;
}

/// Secret storage available to plugins.
pub trait PluginSecretStore: Send + Sync {
    fn get(&self, plugin_id: &PluginKey, name: &str) -> Result<Option<String>, PluginStorageError>;
    fn set(&self, plugin_id: &PluginKey, name: &str, value: &str)
    -> Result<(), PluginStorageError>;
    fn delete(&self, plugin_id: &PluginKey, name: &str) -> Result<(), PluginStorageError>;
    fn list(&self, plugin_id: &PluginKey) -> Result<Vec<String>, PluginStorageError>;
}

/// A separate namespace keeps plugin credentials isolated from other secrets.
pub const PLUGIN_SECRETS_NAMESPACE: &str = "agena.plugin";

/// Plugin state belongs to the selected Agena instance.
pub fn default_storage_root() -> PathBuf {
    agena_storage_layout::StorageLayout::current().plugin_storage_dir()
}

fn validate_namespace(namespace: &str) -> Result<(), PluginStorageError> {
    if namespace.trim().is_empty() {
        Err(PluginStorageError::EmptyNamespace)
    } else if namespace.contains('/') || namespace.contains('\\') {
        Err(PluginStorageError::Data(
            "namespace must not contain path separators".into(),
        ))
    } else {
        Ok(())
    }
}

fn validate_key(key: &str) -> Result<(), PluginStorageError> {
    if key.is_empty() {
        Err(PluginStorageError::EmptyKey)
    } else {
        Ok(())
    }
}

fn ensure_dir(path: &Path) -> Result<(), PluginStorageError> {
    agena_storage_layout::secure_directory(path)?;
    Ok(())
}

pub(super) fn write_secure_file_unlocked(
    path: &Path,
    contents: &[u8],
) -> Result<SecureFileCommit, PluginStorageError> {
    let parent = path.parent().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            format!("plugin storage path has no parent: {}", path.display()),
        )
    })?;
    ensure_dir(parent)?;
    let replace = match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !metadata.permissions().readonly() => true,
        Ok(metadata) if metadata.is_file() => {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "plugin storage target is read-only",
            )
            .into());
        }
        Ok(_) => {
            return Err(PluginStorageError::Data(format!(
                "plugin storage target is not a regular file: {}",
                path.display()
            )));
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error.into()),
    };
    let staged = stage_secure_file(parent, contents)?;
    let cleanup = if replace {
        fs::rename(&staged.0, path)?;
        Ok(())
    } else {
        // Publish without clobbering a file created after preflight.
        fs::hard_link(&staged.0, path)?;
        fs::remove_file(&staged.0)
    };
    Ok(SecureFileCommit { cleanup })
}

/// The destination is visible even if removing its staging name failed.
pub(super) struct SecureFileCommit {
    pub(super) cleanup: io::Result<()>,
}

impl SecureFileCommit {
    pub(super) fn finish(self) -> Result<(), PluginStorageError> {
        self.cleanup.map_err(PluginStorageError::from)
    }
}

struct StagedFile(PathBuf);

impl Drop for StagedFile {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn stage_secure_file(parent: &Path, contents: &[u8]) -> io::Result<StagedFile> {
    let path = parent.join(format!(
        ".agena-plugin-{}.tmp",
        agena_domain::CommandId::new()
    ));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(&path)?;
    let staged = StagedFile(path);
    agena_storage_layout::secure_file(&staged.0)?;
    file.write_all(contents)?;
    file.sync_all()?;
    Ok(staged)
}

fn read_namespace_map(path: &Path) -> Result<BTreeMap<String, String>, PluginStorageError> {
    let text = match fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
        Err(error) => return Err(error.into()),
    };
    if text.trim().is_empty() {
        return Ok(BTreeMap::new());
    }
    serde_json::from_str(&text).map_err(|error| {
        PluginStorageError::data_error("failed to decode the plugin storage namespace", &error)
    })
}

fn storage_scope_dir(root: &Path, locator: &StorageLocator) -> Result<PathBuf, PluginStorageError> {
    let mut p = root.to_path_buf();
    match locator.scope {
        HostStorageScope::Session => {
            let session_id = locator
                .session_id
                .ok_or(PluginStorageError::MissingSessionId)?;
            p.push("session");
            p.push(session_id.to_string());
        }
        HostStorageScope::Workspace => {
            let workspace_root = locator
                .workspace_root
                .as_deref()
                .filter(|value| !value.trim().is_empty())
                .ok_or(PluginStorageError::MissingWorkspaceRoot)?;
            p.push("workspace");
            p.push(agena_storage_layout::workspace_key(Path::new(
                workspace_root,
            )));
        }
        HostStorageScope::Global => {
            p.push("global");
        }
    }
    match locator.visibility {
        HostStorageVisibility::Private => {
            p.push("private");
            p.push(locator.plugin_id.to_string());
        }
        HostStorageVisibility::Shared => {
            p.push("shared");
        }
    }
    Ok(p)
}

pub(super) fn namespace_path(
    root: &Path,
    locator: &StorageLocator,
    namespace: &str,
) -> Result<PathBuf, PluginStorageError> {
    let mut p = storage_scope_dir(root, locator)?;
    p.push(format!("{namespace}.json"));
    Ok(p)
}

/// JSON-on-disk plugin storage. Each storage bucket lives under:
///
/// - `global/private/<plugin_id>/`
/// - `global/shared/`
/// - `workspace/<hash>/private/<plugin_id>/`
/// - `workspace/<hash>/shared/`
/// - `session/<session_id>/private/<plugin_id>/`
/// - `session/<session_id>/shared/`
#[derive(Debug, Clone)]
pub struct FilePluginStorage {
    root: PathBuf,
}

enum RecordCondition<'a> {
    Any,
    Matches(Option<&'a str>),
}

#[derive(Default)]
pub struct StorageCompareExchange {
    pub matched: bool,
    /// The replacement is already visible when a staging warning is present.
    pub staging_cleanup_warning: Option<io::Error>,
}

impl FilePluginStorage {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    /// Compare the exact stored record under the same cross-process lock used
    /// by set and delete. An absent expected value matches only a missing key.
    pub fn compare_exchange(
        &self,
        locator: &StorageLocator,
        namespace: &str,
        key: &str,
        expected: Option<&str>,
        replacement: Option<&str>,
    ) -> Result<bool, PluginStorageError> {
        let outcome =
            self.compare_exchange_report(locator, namespace, key, expected, replacement)?;
        if let Some(error) = outcome.staging_cleanup_warning {
            let _ = writeln!(
                io::stderr().lock(),
                "Plugin storage committed with a staging cleanup failure: {error}"
            );
        }
        Ok(outcome.matched)
    }

    pub fn compare_exchange_report(
        &self,
        locator: &StorageLocator,
        namespace: &str,
        key: &str,
        expected: Option<&str>,
        replacement: Option<&str>,
    ) -> Result<StorageCompareExchange, PluginStorageError> {
        self.update_record(
            locator,
            namespace,
            key,
            RecordCondition::Matches(expected),
            replacement,
            write_secure_file_unlocked,
        )
    }

    fn update_record(
        &self,
        locator: &StorageLocator,
        namespace: &str,
        key: &str,
        condition: RecordCondition<'_>,
        replacement: Option<&str>,
        write: impl FnOnce(&Path, &[u8]) -> Result<SecureFileCommit, PluginStorageError>,
    ) -> Result<StorageCompareExchange, PluginStorageError> {
        validate_namespace(namespace)?;
        validate_key(key)?;
        let path = namespace_path(&self.root, locator, namespace)?;
        agena_runtime_tools::with_file_mutation_locks(std::slice::from_ref(&path), || {
            let mut map = read_namespace_map(&path)?;
            let mut outcome = StorageCompareExchange {
                matched: true,
                staging_cleanup_warning: None,
            };
            if let RecordCondition::Matches(expected) = condition {
                if map.get(key).map(String::as_str) != expected {
                    return Ok(StorageCompareExchange::default());
                }
                if replacement == expected {
                    return Ok(outcome);
                }
            }
            if let Some(value) = replacement {
                map.insert(key.to_owned(), value.to_owned());
            } else if map.remove(key).is_none() {
                return Ok(outcome);
            }
            if map.is_empty() {
                fs::remove_file(&path)?;
            } else {
                let json = serde_json::to_vec_pretty(&map).map_err(|error| {
                    PluginStorageError::data_error(
                        "failed to encode the plugin storage namespace",
                        &error,
                    )
                })?;
                let commit = write(&path, &json)?;
                match condition {
                    RecordCondition::Any => commit.finish()?,
                    RecordCondition::Matches(_) => {
                        outcome.staging_cleanup_warning = commit.cleanup.err()
                    }
                }
            }
            Ok(outcome)
        })?
    }
}

impl PluginStorage for FilePluginStorage {
    fn get(
        &self,
        locator: &StorageLocator,
        namespace: &str,
        key: &str,
    ) -> Result<Option<String>, PluginStorageError> {
        validate_namespace(namespace)?;
        validate_key(key)?;
        let path = namespace_path(&self.root, locator, namespace)?;
        let map = read_namespace_map(&path)?;
        Ok(map.get(key).cloned())
    }

    fn set(
        &self,
        locator: &StorageLocator,
        namespace: &str,
        key: &str,
        value: &str,
    ) -> Result<(), PluginStorageError> {
        self.update_record(
            locator,
            namespace,
            key,
            RecordCondition::Any,
            Some(value),
            write_secure_file_unlocked,
        )
        .map(|_| ())
    }

    fn delete(
        &self,
        locator: &StorageLocator,
        namespace: &str,
        key: &str,
    ) -> Result<(), PluginStorageError> {
        self.update_record(
            locator,
            namespace,
            key,
            RecordCondition::Any,
            None,
            write_secure_file_unlocked,
        )
        .map(|_| ())
    }

    fn list(
        &self,
        locator: &StorageLocator,
        namespace: Option<&str>,
        prefix: Option<&str>,
    ) -> Result<Vec<StoredRecord>, PluginStorageError> {
        if let Some(namespace) = namespace {
            validate_namespace(namespace)?;
            if is_secret_namespace(namespace) {
                return Ok(Vec::new());
            }
            let path = namespace_path(&self.root, locator, namespace)?;
            return namespace_records(&path, namespace, prefix);
        }
        let dir = storage_scope_dir(&self.root, locator)?;
        let namespaces = match fs::read_dir(dir) {
            Ok(namespaces) => namespaces,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(error) => return Err(error.into()),
        };
        let mut entries: Vec<StoredRecord> = Vec::new();
        for ns_entry in namespaces {
            let ns_entry = ns_entry?;
            let path = ns_entry.path();
            let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else {
                continue;
            };
            if path.extension().and_then(|s| s.to_str()) != Some("json") {
                continue;
            }
            if !is_secret_namespace(stem) {
                entries.extend(namespace_records(&path, stem, prefix)?);
            }
        }
        entries.sort_by(|a, b| {
            a.namespace
                .cmp(&b.namespace)
                .then_with(|| a.key.cmp(&b.key))
        });
        Ok(entries)
    }
}

fn is_secret_namespace(namespace: &str) -> bool {
    matches!(namespace, "secrets" | "secrets-store")
}

fn namespace_records(
    path: &Path,
    namespace: &str,
    prefix: Option<&str>,
) -> Result<Vec<StoredRecord>, PluginStorageError> {
    Ok(read_namespace_map(path)?
        .into_keys()
        .filter(|key| prefix.is_none_or(|prefix| key.starts_with(prefix)))
        .map(|key| StoredRecord {
            namespace: namespace.to_owned(),
            key,
        })
        .collect())
}

/// Plugin credentials share the application-managed secret store. Names and
/// values are committed together, so listings cannot drift from stored values.
#[derive(Clone)]
pub struct PluginFileSecretStore {
    inner: Arc<dyn SecretStore>,
}

impl std::fmt::Debug for PluginFileSecretStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginFileSecretStore")
            .finish_non_exhaustive()
    }
}

impl Default for PluginFileSecretStore {
    fn default() -> Self {
        Self::new()
    }
}

impl PluginFileSecretStore {
    pub fn new() -> Self {
        Self::with_secret_store(Arc::new(FileSecretStore::new(PLUGIN_SECRETS_NAMESPACE)))
    }

    pub fn with_secret_store(inner: Arc<dyn SecretStore>) -> Self {
        Self { inner }
    }

    fn prefix(plugin_id: &PluginKey) -> String {
        // Encode the entire plugin identity, including separators. A plugin
        // can never impersonate another plugin by choosing a secret name.
        format!("plugin/{}/", hex::encode(plugin_id.to_string().as_bytes()))
    }

    fn secret_key(plugin_id: &PluginKey, name: &str) -> String {
        format!("{}{name}", Self::prefix(plugin_id))
    }

    fn map_secret_error(error: SecretStoreError) -> PluginStorageError {
        if error.is_unavailable() {
            PluginStorageError::SecretUnavailable(error.to_string())
        } else {
            PluginStorageError::Secret(error.to_string())
        }
    }
}

impl PluginSecretStore for PluginFileSecretStore {
    fn get(&self, plugin_id: &PluginKey, name: &str) -> Result<Option<String>, PluginStorageError> {
        validate_key(name)?;
        self.inner
            .get_secret(&Self::secret_key(plugin_id, name))
            .map_err(Self::map_secret_error)
    }

    fn set(
        &self,
        plugin_id: &PluginKey,
        name: &str,
        value: &str,
    ) -> Result<(), PluginStorageError> {
        validate_key(name)?;
        self.inner
            .set_secret(&Self::secret_key(plugin_id, name), value)
            .map_err(Self::map_secret_error)
    }

    fn delete(&self, plugin_id: &PluginKey, name: &str) -> Result<(), PluginStorageError> {
        validate_key(name)?;
        self.inner
            .delete_secret(&Self::secret_key(plugin_id, name))
            .map_err(Self::map_secret_error)
    }

    fn list(&self, plugin_id: &PluginKey) -> Result<Vec<String>, PluginStorageError> {
        let prefix = Self::prefix(plugin_id);
        Ok(self
            .inner
            .list_secret_keys()
            .map_err(Self::map_secret_error)?
            .into_iter()
            .filter_map(|key| key.strip_prefix(&prefix).map(str::to_owned))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn locator() -> StorageLocator {
        StorageLocator::new(
            HostStorageScope::Session,
            HostStorageVisibility::Shared,
            "agena.plan".parse().unwrap(),
            Some(1),
            None,
        )
        .unwrap()
    }

    #[test]
    fn first_write_cas_reports_publication_even_if_staging_cleanup_fails() {
        let directory = tempfile::tempdir().unwrap();
        let store = FilePluginStorage::new(directory.path());
        let locator = locator();
        let outcome = store
            .update_record(
                &locator,
                "workflow_plan",
                "active",
                RecordCondition::Matches(None),
                Some("first revision"),
                |path, bytes| {
                    // Inject the unlink failure after the real first-write link.
                    assert!(!path.exists());
                    let mut publication = write_secure_file_unlocked(path, bytes)?;
                    assert!(path.exists());
                    publication.cleanup = Err(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        "staging unlink failed",
                    ));
                    Ok(publication)
                },
            )
            .unwrap();
        assert!(outcome.matched);
        assert_eq!(
            outcome.staging_cleanup_warning.unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
        assert_eq!(
            store
                .get(&locator, "workflow_plan", "active")
                .unwrap()
                .as_deref(),
            Some("first revision")
        );
        assert!(
            !store
                .compare_exchange(
                    &locator,
                    "workflow_plan",
                    "active",
                    None,
                    Some("different revision")
                )
                .unwrap()
        );
    }

    #[test]
    fn stale_updates_and_deletes_preserve_concurrent_plan_progress() {
        let directory = tempfile::tempdir().unwrap();
        let first = FilePluginStorage::new(directory.path());
        let second = FilePluginStorage::new(directory.path());
        let locator = locator();
        let namespace = "workflow_plan";
        let key = "active";
        let original = r#"{"revision":"r1","step":1,"autorun":true}"#;
        let progressed = r#"{"revision":"r2","step":2,"autorun":true}"#;
        let cancelled = r#"{"revision":"r3","step":2,"autorun":false}"#;

        assert!(
            first
                .compare_exchange(&locator, namespace, key, None, Some(original))
                .unwrap()
        );
        let expected = first.get(&locator, namespace, key).unwrap().unwrap();
        assert!(
            second
                .compare_exchange(&locator, namespace, key, Some(original), Some(progressed))
                .unwrap()
        );
        assert!(
            !first
                .compare_exchange(&locator, namespace, key, Some(&expected), Some(cancelled))
                .unwrap()
        );
        assert!(
            !first
                .compare_exchange(&locator, namespace, key, Some(&expected), None)
                .unwrap()
        );
        assert!(
            !first
                .compare_exchange(&locator, namespace, key, None, Some(original))
                .unwrap()
        );
        assert_eq!(
            first.get(&locator, namespace, key).unwrap().as_deref(),
            Some(progressed)
        );
        assert!(
            first
                .compare_exchange(&locator, namespace, key, Some(progressed), Some(cancelled))
                .unwrap()
        );
        assert_eq!(
            second.get(&locator, namespace, key).unwrap().as_deref(),
            Some(cancelled)
        );
    }

    #[test]
    fn filtered_list_reads_the_selected_namespace_and_filters_keys() {
        let directory = tempfile::tempdir().unwrap();
        let store = FilePluginStorage::new(directory.path());
        let locator = locator();
        store.set(&locator, "plans", "active/1", "value").unwrap();
        store.set(&locator, "plans", "archived/1", "value").unwrap();
        fs::write(
            namespace_path(directory.path(), &locator, "other").unwrap(),
            "broken",
        )
        .unwrap();
        let visible = store
            .list(&locator, Some("plans"), Some("active/"))
            .unwrap();
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].namespace, "plans");
        assert_eq!(visible[0].key, "active/1");
        assert!(store.list(&locator, None, None).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn staged_file_is_private_before_publication_and_replacement() {
        use std::os::unix::fs::PermissionsExt as _;

        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("record.json");
        let staged = stage_secure_file(directory.path(), b"staged").unwrap();
        assert!(!path.exists());
        assert_eq!(
            fs::metadata(&staged.0).unwrap().permissions().mode() & 0o777,
            0o600
        );

        fs::write(&path, b"old").unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        write_secure_file_unlocked(&path, b"new")
            .unwrap()
            .finish()
            .unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
        assert_eq!(
            fs::metadata(&path).unwrap().permissions().mode() & 0o777,
            0o600
        );
    }
}
