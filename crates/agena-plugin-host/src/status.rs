//! Plugin daemon lifecycle status registry.
//!
//! Tracks per-plugin runtime state so that operators (and other plugins, when
//! authorized via `HostCapability::PluginStatus`) can observe pid, restart
//! count, last exit code and last error for stdio-style daemons. Non-stdio
//! transports (`inproc`, `cdylib`, `http`, `wasm`) report `Running` with no
//! pid/restart fields populated.

use std::sync::RwLock;
use std::time::{SystemTime, UNIX_EPOCH};
use std::{collections::HashMap, fmt};

use crate::sdk::PluginKey;

pub use agena_plugin_sdk::inspection::{PluginRunState, PluginStatus};

/// Return the current wall-clock timestamp in milliseconds since the Unix epoch.
pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or_default()
}

/// Process-local registry shared between [`crate::host::PluginHost`] and the
/// transports that update lifecycle state.
#[derive(Debug, Default)]
/// Registry of plugin statuses.
pub struct StatusRegistry {
    inner: RwLock<HashMap<PluginKey, PluginStatus>>,
}

impl StatusRegistry {
    /// Create an empty status registry.
    pub fn new() -> Self {
        Self {
            inner: RwLock::new(HashMap::new()),
        }
    }

    /// Insert or replace the status entry for `status.key()`.
    pub fn set(&self, status: PluginStatus) {
        let mut guard = self.inner.write().unwrap_or_else(|error| {
            tracing::error!(
                diagnostic = %error,
                "plugin status registry lock is poisoned while setting status; recovering state"
            );
            error.into_inner()
        });
        guard.insert(status.key(), status);
    }

    /// Remove the status entry for `plugin_id`, if present.
    pub fn remove(&self, plugin_id: &PluginKey) {
        self.inner
            .write()
            .unwrap_or_else(|error| {
                tracing::error!(
                    plugin = %plugin_id,
                    diagnostic = %error,
                    "plugin status registry lock is poisoned while removing status; recovering state"
                );
                error.into_inner()
            })
            .remove(plugin_id);
    }

    /// Look up the current status snapshot for `plugin_id`.
    pub fn get(&self, plugin_id: &PluginKey) -> Option<PluginStatus> {
        self.inner
            .read()
            .unwrap_or_else(|error| {
                tracing::error!(
                    plugin = %plugin_id,
                    diagnostic = %error,
                    "plugin status registry lock is poisoned while reading status; recovering state"
                );
                error.into_inner()
            })
            .get(plugin_id)
            .cloned()
    }

    /// Return all tracked plugin statuses sorted lexicographically by plugin id.
    pub fn list(&self) -> Vec<PluginStatus> {
        let mut entries = self
            .inner
            .read()
            .unwrap_or_else(|error| {
                tracing::error!(
                    diagnostic = %error,
                    "plugin status registry lock is poisoned while listing statuses; recovering state"
                );
                error.into_inner()
            })
            .values()
            .cloned()
            .collect::<Vec<_>>();
        entries.sort_by(|a, b| a.plugin_id.cmp(&b.plugin_id));
        entries
    }

    /// Apply an in-place mutation to the status entry for `plugin_id`, if present.
    pub fn update<F>(&self, plugin_id: &PluginKey, mutator: F)
    where
        F: FnOnce(&mut PluginStatus),
    {
        let mut guard = self.inner.write().unwrap_or_else(|error| {
            tracing::error!(
                plugin = %plugin_id,
                diagnostic = %error,
                "plugin status registry lock is poisoned while updating status; recovering state"
            );
            error.into_inner()
        });
        if let Some(status) = guard.get_mut(plugin_id) {
            mutator(status);
        }
    }

    /// Mark `plugin_id` as running with optional OS process id `pid`, incrementing
    /// restart counters when `is_restart` is `true`.
    pub fn record_started(&self, plugin_id: &PluginKey, pid: Option<u32>, is_restart: bool) {
        self.update(plugin_id, |status| {
            status.state = PluginRunState::Running;
            status.pid = pid;
            status.last_failure = None;
            if is_restart {
                status.restart_count = status.restart_count.saturating_add(1);
                status.last_restart_at_ms = Some(now_ms());
            }
        });
    }

    /// Mark `plugin_id` as failed after a transport spawn error.
    pub fn record_spawn_failure(&self, plugin_id: &PluginKey, diagnostic: impl fmt::Display) {
        let failure = plugin_lifecycle_failure(plugin_id, diagnostic);
        self.update(plugin_id, |status| {
            status.state = PluginRunState::Failed;
            status.last_failure = Some(failure);
            status.pid = None;
        });
    }

    /// Record a plugin process exit, transitioning to `Restarting`, `Stopped`, or `Failed`.
    pub fn record_exit(
        &self,
        plugin_id: &PluginKey,
        will_restart: bool,
        exit_code: Option<i32>,
        message: Option<String>,
    ) {
        let failure = message.map(|diagnostic| plugin_lifecycle_failure(plugin_id, diagnostic));
        self.update(plugin_id, |status| {
            status.state = if will_restart {
                PluginRunState::Restarting
            } else if exit_code == Some(0) && failure.is_none() {
                PluginRunState::Stopped
            } else {
                PluginRunState::Failed
            };
            status.pid = None;
            status.last_exit_code = exit_code;
            status.last_failure = failure;
        });
    }

    /// Mark `plugin_id` as cleanly stopped and clear its process id.
    pub fn record_stopped(&self, plugin_id: &PluginKey) {
        self.update(plugin_id, |status| {
            status.state = PluginRunState::Stopped;
            status.pid = None;
        });
    }
}

fn plugin_lifecycle_failure(
    plugin_id: &PluginKey,
    diagnostic: impl fmt::Display,
) -> agena_failure::UserProblem {
    let failure = agena_failure::Failure::new(
        agena_failure::FailureCode::new("plugin.lifecycle_failed"),
        agena_failure::FailureCategory::DependencyUnavailable,
        agena_failure::FailureResponsibility::Dependency,
        agena_failure::RetryDirective::Backoff,
        agena_failure::RecoveryDirective::RestartPlugin,
        agena_failure::FailureImpact::RuntimeDegraded,
        agena_failure::UserPresentation::new(
            "plugin-lifecycle-failed",
            "The plugin stopped unexpectedly. Restart the plugin and try again.",
        ),
    );
    tracing::error!(
        plugin_id = %plugin_id,
        failure_id = %failure.id,
        diagnostic = %diagnostic,
        "plugin lifecycle failure"
    );
    failure.into()
}
