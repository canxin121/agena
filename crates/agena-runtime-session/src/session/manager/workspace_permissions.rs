//! Dynamic per-workspace static security configuration resolution.
//!
//! Sessions (both native and ACP) may belong to registered workspaces other
//! than the server's startup `--workspace`. Instead of inheriting the startup
//! workspace's `.agena/config.json`, alternate workspaces layer their own
//! `<workspace>/.agena/config.json` security settings (`permission`,
//! `permission_profile`, `sandbox`, `resource_guard`) directly onto the live
//! global baseline.

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::Arc,
    time::SystemTime,
};

use agena_domain::PermissionConfig;
use agena_runtime_contracts::authorization::{
    ExecutionPrincipal, validate_permission_config, validate_permission_config_for_workspace,
};
use agena_runtime_contracts::permission::{PermissionPolicy, ToolPermissionPolicy};
use parking_lot::Mutex;

use super::{ExecutionState, SessionManager};
use crate::AppError;

const MAX_CACHED_WORKSPACES: usize = 128;

#[derive(Debug, Clone)]
pub(super) struct WorkspaceSecurityConfig {
    pub(super) permission: PermissionConfig,
    pub(super) sandbox_enabled: bool,
    pub(super) resource_guard: bool,
    /// True when resolved for a registered workspace other than the server's
    /// startup workspace, so `ToolExecutor` should adopt its `sandbox_enabled`
    /// and `resource_guard` settings.
    pub(super) override_execution_settings: bool,
}

impl WorkspaceSecurityConfig {
    pub(super) fn execution_settings_override(&self) -> Option<(bool, bool)> {
        self.override_execution_settings
            .then_some((self.sandbox_enabled, self.resource_guard))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileStamp {
    exists: bool,
    len: u64,
    modified: Option<SystemTime>,
}

#[derive(Debug, Clone)]
struct CachedWorkspaceSecurity {
    global_generation: u64,
    stamp: FileStamp,
    outcome: Result<WorkspaceSecurityConfig, String>,
}

#[derive(Default)]
pub(super) struct WorkspaceSecurityCache {
    entries: Mutex<HashMap<PathBuf, CachedWorkspaceSecurity>>,
}

impl WorkspaceSecurityCache {
    fn get(
        &self,
        project_path: &Path,
        global_generation: u64,
        stamp: &FileStamp,
    ) -> Option<Result<WorkspaceSecurityConfig, String>> {
        let entries = self.entries.lock();
        let cached = entries.get(project_path)?;
        if cached.global_generation == global_generation && &cached.stamp == stamp {
            Some(cached.outcome.clone())
        } else {
            None
        }
    }

    fn insert(
        &self,
        project_path: PathBuf,
        global_generation: u64,
        stamp: FileStamp,
        outcome: Result<WorkspaceSecurityConfig, String>,
    ) {
        let mut entries = self.entries.lock();
        if entries.len() >= MAX_CACHED_WORKSPACES && !entries.contains_key(&project_path) {
            entries.clear();
        }
        entries.insert(
            project_path,
            CachedWorkspaceSecurity {
                global_generation,
                stamp,
                outcome,
            },
        );
    }

    pub(super) fn clear(&self) {
        self.entries.lock().clear();
    }
}

fn read_file_stamp(path: &Path) -> FileStamp {
    match std::fs::metadata(path) {
        Ok(meta) => FileStamp {
            exists: true,
            len: meta.len(),
            modified: meta.modified().ok(),
        },
        Err(_) => FileStamp {
            exists: false,
            len: 0,
            modified: None,
        },
    }
}

fn is_same_workspace(left: &Path, right: &Path) -> bool {
    if left == right {
        return true;
    }
    match (std::fs::canonicalize(left), std::fs::canonicalize(right)) {
        (Ok(left), Ok(right)) => left == right,
        _ => false,
    }
}

fn env_disables_sandbox() -> bool {
    std::env::var("AGENA_SANDBOX")
        .ok()
        .or_else(|| std::env::var("AGENA_SHELL_SANDBOX").ok())
        .is_some_and(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "disabled" | "false" | "0" | "off"
            )
        })
}

fn load_alternate_workspace_security(
    workspace_root: &Path,
    project_path: &Path,
    global_state: &ExecutionState,
) -> Result<WorkspaceSecurityConfig, String> {
    let project_file = agena_runtime_config::RawConfigFile::read(project_path)
        .map_err(|error| error.to_string())?;
    let global_config = &global_state.config;
    let global_resource_guard = global_state.executor.configured_resource_guard();

    if !project_file.found {
        return Ok(WorkspaceSecurityConfig {
            permission: global_config.permission.clone(),
            sandbox_enabled: global_config.sandbox_enabled,
            resource_guard: global_resource_guard,
            override_execution_settings: true,
        });
    }

    if project_file.config.access_control.is_some() {
        return Err(
            "access_control is instance-owned; edit it in global settings, not a workspace file"
                .into(),
        );
    }
    if project_file.config.acp.is_some() {
        return Err(
            "acp is instance-owned; edit it in global settings, not a workspace file".into(),
        );
    }

    let sandbox_enabled = if env_disables_sandbox() {
        false
    } else {
        project_file
            .config
            .sandbox
            .unwrap_or(global_config.sandbox_enabled)
    };
    let resource_guard = project_file
        .config
        .resource_guard
        .unwrap_or(global_resource_guard);

    let permission = if let Some(profile_id) = project_file
        .config
        .permission_profile
        .as_deref()
        .filter(|id| !id.is_empty())
    {
        global_config
            .access_control
            .standalone_permission(profile_id)
            .map_err(|error| format!("permission_profile: {error}"))?
    } else {
        let mut base = global_config.permission.clone();
        if let Some(overlay) = project_file.config.permission {
            base.merge_from(overlay);
        }
        base
    };

    validate_permission_config(&permission).map_err(|error| error.to_string())?;
    validate_permission_config_for_workspace(&permission, workspace_root)
        .map_err(|error| error.to_string())?;
    if sandbox_enabled {
        let principal = ExecutionPrincipal::new(
            PermissionPolicy::allow_all(),
            ToolPermissionPolicy::allow_all(),
        )
        .try_apply_permission_config(&permission)
        .map_err(|error| format!("workspace sandbox permission: {error}"))?;
        principal
            .sandbox_permission_snapshot(workspace_root)
            .filesystem_policy()
            .map_err(|error| format!("workspace sandbox permission: {error}"))?;
    }

    Ok(WorkspaceSecurityConfig {
        permission,
        sandbox_enabled,
        resource_guard,
        override_execution_settings: true,
    })
}

impl SessionManager {
    /// Resolve the effective workspace security layer (`permission`,
    /// `sandbox_enabled`, `resource_guard`) for `workspace_id`.
    ///
    /// Sessions on the server's active startup workspace (or global sessions)
    /// reuse `state` directly with zero extra disk I/O. Sessions belonging to
    /// another registered workspace dynamically layer that workspace's own
    /// `.agena/config.json` onto `global_state`.
    pub(super) async fn workspace_security_config(
        &self,
        workspace_id: Option<i64>,
        state: &ExecutionState,
    ) -> Result<WorkspaceSecurityConfig, AppError> {
        let default_for_state = || WorkspaceSecurityConfig {
            permission: state.config.permission.clone(),
            sandbox_enabled: state.config.sandbox_enabled,
            resource_guard: state.executor.configured_resource_guard(),
            override_execution_settings: false,
        };
        let Some(workspace_id) = workspace_id else {
            return Ok(default_for_state());
        };
        let workspace_root = self.workspace_root_by_id(workspace_id).await?;
        let active_root = state.executor.workspace_root();
        if !active_root.as_os_str().is_empty() && is_same_workspace(&workspace_root, active_root) {
            return Ok(default_for_state());
        }
        let project_path = agena_runtime_config::project_config_path(&workspace_root);
        let stamp = read_file_stamp(&project_path);
        if active_root.as_os_str().is_empty() && !stamp.exists {
            return Ok(default_for_state());
        }
        let global_generation = self
            .global_config_generation
            .load(std::sync::atomic::Ordering::Acquire);
        if let Some(cached) =
            self.workspace_security_cache
                .get(&project_path, global_generation, &stamp)
        {
            return cached.map_err(AppError::Config);
        }
        let global_state = self.global_state.load_full();
        let root_for_load = workspace_root.clone();
        let path_for_load = project_path.clone();
        let global_for_load = Arc::clone(&global_state);
        let outcome = tokio::task::spawn_blocking(move || {
            load_alternate_workspace_security(&root_for_load, &path_for_load, &global_for_load)
        })
        .await
        .map_err(|error| AppError::internal_error(&error))?;
        self.workspace_security_cache.insert(
            project_path,
            global_generation,
            stamp,
            outcome.clone(),
        );
        outcome.map_err(AppError::Config)
    }
}
