//! Disk-backed registry and Chrome profile directories for persistent browser contexts.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use agena_plugin_host::{PluginError, sdk::Result as SdkResult};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::BrowserOwner;
use super::contexts::ContextOwner;

const MANIFEST_FILE: &str = "contexts.json";
const PROFILES_DIR: &str = "profiles";
const MAX_PERSISTENT_CONTEXTS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "scope", rename_all = "snake_case")]
pub(super) enum PersistedOwner {
    Session {
        workspace: PathBuf,
        session_id: Option<i64>,
    },
    Workspace {
        workspace: PathBuf,
    },
    Bot {
        bot_id: Uuid,
    },
    Global,
}

impl From<&ContextOwner> for PersistedOwner {
    fn from(owner: &ContextOwner) -> Self {
        match owner {
            ContextOwner::Session(owner) => Self::Session {
                workspace: owner.workspace.clone(),
                session_id: owner.session_id,
            },
            ContextOwner::Workspace(workspace) => Self::Workspace {
                workspace: workspace.clone(),
            },
            ContextOwner::Bot(bot_id) => Self::Bot { bot_id: *bot_id },
            ContextOwner::Global => Self::Global,
        }
    }
}

impl PersistedOwner {
    pub(super) fn to_context_owner(&self) -> ContextOwner {
        match self {
            Self::Session {
                workspace,
                session_id,
            } => ContextOwner::Session(BrowserOwner {
                workspace: workspace.clone(),
                session_id: *session_id,
                acp_scope: false,
            }),
            Self::Workspace { workspace } => ContextOwner::Workspace(workspace.clone()),
            Self::Bot { bot_id } => ContextOwner::Bot(*bot_id),
            Self::Global => ContextOwner::Global,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct PersistedContextRecord {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) owner: PersistedOwner,
    #[serde(default)]
    pub(super) keep_alive: bool,
    pub(super) created_at_ms: i64,
}

#[derive(Debug, Default, Serialize, Deserialize)]
struct PersistedManifest {
    #[serde(default)]
    contexts: Vec<PersistedContextRecord>,
}

pub(super) struct PersistentContextStore {
    root: PathBuf,
    records: Mutex<BTreeMap<String, PersistedContextRecord>>,
}

impl PersistentContextStore {
    pub(super) fn open(root: PathBuf) -> Self {
        let mut records = BTreeMap::new();
        let manifest_path = root.join(MANIFEST_FILE);
        if let Ok(bytes) = fs::read(&manifest_path) {
            match serde_json::from_slice::<PersistedManifest>(&bytes) {
                Ok(manifest) => {
                    for record in manifest.contexts {
                        if is_safe_context_id(&record.id) && !record.name.trim().is_empty() {
                            records.insert(record.id.clone(), record);
                        }
                    }
                }
                Err(error) => {
                    tracing::warn!(
                        path = %manifest_path.display(),
                        %error,
                        "failed to parse persisted browser contexts manifest; starting empty"
                    );
                }
            }
        }
        Self {
            root,
            records: Mutex::new(records),
        }
    }

    pub(super) fn list(&self) -> Vec<PersistedContextRecord> {
        self.records
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .values()
            .cloned()
            .collect()
    }

    pub(super) fn get(&self, id: &str) -> Option<PersistedContextRecord> {
        self.records
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .get(id)
            .cloned()
    }

    pub(super) fn profile_dir(&self, id: &str) -> SdkResult<PathBuf> {
        if !is_safe_context_id(id) {
            return Err(PluginError::invalid_params("Invalid browser context ID."));
        }
        Ok(self.root.join(PROFILES_DIR).join(id))
    }

    pub(super) fn ensure_profile_dir(&self, id: &str) -> SdkResult<PathBuf> {
        let dir = self.profile_dir(id)?;
        ensure_private_dir(&self.root)?;
        ensure_private_dir(&self.root.join(PROFILES_DIR))?;
        ensure_private_dir(&dir)?;
        Ok(dir)
    }

    pub(super) fn create_or_get(
        &self,
        owner: &ContextOwner,
        name: String,
        keep_alive: bool,
    ) -> SdkResult<(PersistedContextRecord, bool)> {
        let persisted_owner = PersistedOwner::from(owner);
        let mut records = self
            .records
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        if let Some(existing) = records
            .values()
            .find(|record| record.owner == persisted_owner && record.name == name)
            .cloned()
        {
            return Ok((existing, false));
        }
        if records.len() >= MAX_PERSISTENT_CONTEXTS {
            return Err(PluginError::invalid_params(
                "Persistent browser context quota reached. Use browser.close_context to free a context.",
            ));
        }
        let id = format!("pctx_{}", Uuid::new_v4().simple());
        let record = PersistedContextRecord {
            id: id.clone(),
            name,
            owner: persisted_owner,
            keep_alive,
            created_at_ms: chrono::Utc::now().timestamp_millis(),
        };
        ensure_private_dir(&self.root)?;
        ensure_private_dir(&self.root.join(PROFILES_DIR))?;
        ensure_private_dir(&self.root.join(PROFILES_DIR).join(&id))?;
        records.insert(id, record.clone());
        self.save_locked(&records)?;
        Ok((record, true))
    }

    pub(super) fn rename(&self, id: &str, name: String) -> SdkResult<PersistedContextRecord> {
        let mut records = self
            .records
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(owner) = records.get(id).map(|record| record.owner.clone()) else {
            return Err(PluginError::invalid_params(
                "Browser context was not found.",
            ));
        };
        if records
            .values()
            .any(|record| record.id != id && record.owner == owner && record.name == name)
        {
            return Err(PluginError::invalid_params(
                "A browser context with that name already exists in this scope.",
            ));
        }
        let record = records.get_mut(id).expect("persisted record checked above");
        record.name = name;
        let updated = record.clone();
        self.save_locked(&records)?;
        Ok(updated)
    }

    pub(super) fn set_keep_alive(
        &self,
        id: &str,
        keep_alive: bool,
    ) -> SdkResult<PersistedContextRecord> {
        let mut records = self
            .records
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(record) = records.get_mut(id) else {
            return Err(PluginError::invalid_params(
                "Browser context was not found. Use browser.contexts to list active contexts.",
            ));
        };
        record.keep_alive = keep_alive;
        let updated = record.clone();
        self.save_locked(&records)?;
        Ok(updated)
    }

    pub(super) fn remove(&self, id: &str) -> SdkResult<Option<PersistedContextRecord>> {
        let mut records = self
            .records
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let removed = records.remove(id);
        if removed.is_some() {
            self.save_locked(&records)?;
        }
        Ok(removed)
    }

    #[cfg(test)]
    pub(super) fn delete_profile_dir(&self, id: &str) {
        if let Ok(dir) = self.profile_dir(id)
            && dir.exists()
        {
            for attempt in 0..3 {
                match fs::remove_dir_all(&dir) {
                    Ok(()) => break,
                    Err(_) if attempt < 2 => {
                        std::thread::sleep(std::time::Duration::from_millis(100));
                    }
                    Err(error) => {
                        tracing::warn!(
                            path = %dir.display(),
                            %error,
                            "failed to remove persistent browser profile directory"
                        );
                    }
                }
            }
        }
    }

    fn save_locked(&self, records: &BTreeMap<String, PersistedContextRecord>) -> SdkResult<()> {
        ensure_private_dir(&self.root)?;
        let manifest = PersistedManifest {
            contexts: records.values().cloned().collect(),
        };
        let bytes = serde_json::to_vec_pretty(&manifest)
            .map_err(|error| PluginError::internal_error(&error))?;
        let manifest_path = self.root.join(MANIFEST_FILE);
        let tmp_path = self
            .root
            .join(format!("{MANIFEST_FILE}.{}.tmp", Uuid::new_v4().simple()));
        write_private_file(&tmp_path, &bytes)?;
        fs::rename(&tmp_path, &manifest_path).map_err(|error| {
            let _ = fs::remove_file(&tmp_path);
            PluginError::internal(format!(
                "Failed to persist browser contexts manifest: {error}"
            ))
        })?;
        Ok(())
    }
}

fn is_safe_context_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn ensure_private_dir(path: &Path) -> SdkResult<()> {
    if !path.exists() {
        fs::create_dir_all(path).map_err(|error| {
            PluginError::internal(format!(
                "Failed to create browser storage directory {}: {error}",
                path.display()
            ))
        })?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(path, fs::Permissions::from_mode(0o700));
    }
    Ok(())
}

fn write_private_file(path: &Path, bytes: &[u8]) -> SdkResult<()> {
    #[cfg(unix)]
    {
        use std::io::Write;
        use std::os::unix::fs::OpenOptionsExt;
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(path)
            .map_err(|error| {
                PluginError::internal(format!(
                    "Failed to create browser manifest file {}: {error}",
                    path.display()
                ))
            })?;
        file.write_all(bytes)
            .and_then(|()| file.sync_all())
            .map_err(|error| {
                PluginError::internal(format!(
                    "Failed to write browser manifest file {}: {error}",
                    path.display()
                ))
            })?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        fs::write(path, bytes).map_err(|error| {
            PluginError::internal(format!(
                "Failed to write browser manifest file {}: {error}",
                path.display()
            ))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn persistent_contexts_survive_store_reload_and_remove_cleans_profile() {
        let dir = tempfile::tempdir().unwrap();
        let store = PersistentContextStore::open(dir.path().to_path_buf());
        let (record, created) = store
            .create_or_get(&ContextOwner::Global, "github".to_string(), true)
            .unwrap();
        assert!(created);
        assert!(record.id.starts_with("pctx_"));
        let profile = store.profile_dir(&record.id).unwrap();
        assert!(profile.is_dir());

        // Same owner + name reuses the existing persistent context.
        let (reused, created_again) = store
            .create_or_get(&ContextOwner::Global, "github".to_string(), false)
            .unwrap();
        assert!(!created_again);
        assert_eq!(reused.id, record.id);

        // Reload from disk (simulating Agena restart).
        let reloaded = PersistentContextStore::open(dir.path().to_path_buf());
        let loaded = reloaded.get(&record.id).expect("persisted record");
        assert_eq!(loaded.name, "github");
        assert_eq!(loaded.owner, PersistedOwner::Global);
        assert!(loaded.keep_alive);

        // Removing deletes record and profile dir.
        let removed = reloaded.remove(&record.id).unwrap();
        assert!(removed.is_some());
        reloaded.delete_profile_dir(&record.id);
        assert!(!profile.exists());
        assert!(
            PersistentContextStore::open(dir.path().to_path_buf())
                .list()
                .is_empty()
        );
    }
}
