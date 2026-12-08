use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Kind of a runtime background task.
pub enum RuntimeBackgroundTaskKind {
    ModelCatalogRefresh,
    RuntimeReload,
    MarketplaceRegistrySync,
    MarketplacePluginInstall,
    MarketplacePluginUninstall,
    MarketplacePluginUpgrade,
}

impl RuntimeBackgroundTaskKind {
    /// Returns the default human-readable title for this background task kind.
    pub fn title(self) -> &'static str {
        match self {
            Self::ModelCatalogRefresh => "Refresh model catalog",
            Self::RuntimeReload => "Reload runtime",
            Self::MarketplaceRegistrySync => "Sync marketplace registry",
            Self::MarketplacePluginInstall => "Install marketplace plugin",
            Self::MarketplacePluginUninstall => "Uninstall marketplace plugin",
            Self::MarketplacePluginUpgrade => "Upgrade marketplace plugin",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Origin of a runtime background task.
pub enum RuntimeBackgroundTaskOrigin {
    System,
    User,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
/// Status of a runtime background task.
pub enum RuntimeBackgroundTaskStatus {
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
/// A runtime background task.
pub struct RuntimeBackgroundTask {
    pub id: String,
    pub kind: RuntimeBackgroundTaskKind,
    pub origin: RuntimeBackgroundTaskOrigin,
    pub title: String,
    pub status: RuntimeBackgroundTaskStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<agena_failure::Failure>,
    pub created_at: DateTime<Utc>,
    pub started_at: DateTime<Utc>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<DateTime<Utc>>,
    pub cancellable: bool,
}

impl RuntimeBackgroundTask {
    /// Returns `true` while this background task is in the `Running` state.
    pub fn is_running(&self) -> bool {
        self.status == RuntimeBackgroundTaskStatus::Running
    }
}

#[derive(Debug, Clone)]
/// Start of a runtime background task.
pub struct RuntimeBackgroundTaskStart {
    pub started: bool,
    pub task: RuntimeBackgroundTask,
}

#[derive(Debug, Clone)]
/// Outcome of a runtime background task.
pub enum RuntimeBackgroundTaskOutcome {
    Succeeded { message: Option<String> },
    Cancelled { message: Option<String> },
}

impl RuntimeBackgroundTaskOutcome {
    /// Constructs a `Succeeded` outcome carrying a completion summary message.
    pub fn succeeded(message: impl Into<String>) -> Self {
        Self::Succeeded {
            message: Some(message.into()),
        }
    }

    /// Constructs a `Cancelled` outcome carrying a cancellation summary message.
    pub fn cancelled(message: impl Into<String>) -> Self {
        Self::Cancelled {
            message: Some(message.into()),
        }
    }
}

#[derive(Debug, thiserror::Error)]
/// Error controlling a background task.
pub enum RuntimeBackgroundTaskControlError {
    #[error("runtime is shutting down")]
    Shutdown,
    #[error(
        "runtime background task capacity ({limit}) is full; wait for a task to finish and retry"
    )]
    Capacity { limit: usize },
    #[error("no Tokio runtime is available to execute the background task")]
    ExecutorUnavailable,
    #[error("background task `{0}` not found")]
    NotFound(String),
    #[error("background task `{0}` is not running")]
    NotRunning(String),
    #[error("background task `{0}` cannot be cancelled")]
    NotCancellable(String),
}
