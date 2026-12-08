//! Session storage accounting, cleanup previews, and database space reclamation ports.

use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::{Result, SessionId};
use crate::backend::kernel::KernelBackend;

/// Categorized byte footprint of a single session across database and filesystem storage.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct SessionStorageBytes {
    pub conversation: u64,
    pub recordings: u64,
    pub media: u64,
    pub files: u64,
    pub cache: u64,
    pub plugins: u64,
}

impl SessionStorageBytes {
    /// Returns the saturating sum across all storage categories.
    pub fn total(self) -> u64 {
        [
            self.conversation,
            self.recordings,
            self.media,
            self.files,
            self.cache,
            self.plugins,
        ]
        .into_iter()
        .fold(0, u64::saturating_add)
    }
}

/// Storage accounting summary for one session in a `SessionStorageList`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionStorageSummary {
    pub session_id: SessionId,
    pub title: String,
    pub workspace_id: Option<i64>,
    pub workspace_name: Option<String>,
    pub bot_id: Option<String>,
    pub bot_name: Option<String>,
    pub surface: Option<String>,
    pub deleted: bool,
    pub busy: bool,
    pub busy_reason: Option<StorageProtection>,
    pub modified_at_ms: i64,
    pub bytes: SessionStorageBytes,
}

/// Reason a session or file is protected from storage cleanup or purge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageProtection {
    Running,
    Shared,
    Referenced,
    Unmanaged,
    Reading,
}

/// Category of a filesystem artifact associated with a session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionFileKind {
    Upload,
    Artifact,
    Cache,
    Plugin,
}

/// One file entry listed under a session's storage detail view.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionStorageFile {
    pub id: String,
    pub name: String,
    pub kind: SessionFileKind,
    pub bytes: u64,
    pub protection: Option<StorageProtection>,
}

/// Detailed storage breakdown, paginated files, and active cleanup operation for one session.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionStorageDetail {
    #[serde(flatten)]
    pub summary: SessionStorageSummary,
    pub shared_history: bool,
    pub files: Vec<SessionStorageFile>,
    pub file_count: usize,
    pub removable_recording_bytes: u64,
    pub operation: Option<StorageOperation>,
}

/// Filter and pagination parameters for `SessionStorage::list`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct SessionStorageQuery {
    pub offset: Option<usize>,
    pub limit: Option<usize>,
    pub bot: Option<String>,
    pub scope: Option<SessionStorageScope>,
    pub search: Option<String>,
    pub refresh: Option<bool>,
}

/// File-list pagination parameters for `SessionStorage::detail`.
#[derive(Debug, Clone, Copy, Default, Deserialize)]
pub struct SessionStorageDetailQuery {
    pub file_offset: Option<usize>,
    pub file_limit: Option<usize>,
}

/// High-level ownership scope filter for session storage listings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionStorageScope {
    Project,
    Bot,
    Deleted,
}

/// Paginated storage inventory across sessions, Bots, shared directories, and the database.
#[derive(Debug, Clone, Serialize)]
pub struct SessionStorageList {
    pub items: Vec<SessionStorageSummary>,
    pub total: usize,
    pub measured_at_ms: i64,
    pub bytes: u64,
    pub bots: Vec<StorageBot>,
    pub database: DatabaseStorage,
    pub shared: SharedStorage,
}

/// Per-Bot storage footprint across sessions, profiles, and channel files.
#[derive(Debug, Clone, Serialize)]
pub struct StorageBot {
    pub id: String,
    pub name: String,
    pub session_count: usize,
    pub session_bytes: u64,
    pub profile_bytes: u64,
    pub channel_bytes: u64,
    pub channel_files: u64,
}

/// Instance-wide shared storage byte totals outside individual sessions.
#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct SharedStorage {
    pub workspace_files: u64,
    pub web: u64,
    pub memory: u64,
    pub logs: u64,
    pub plugins: u64,
}

/// SQLite database file, WAL, and reclaimable free-page byte counts.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct DatabaseStorage {
    pub file_bytes: u64,
    pub wal_bytes: u64,
    pub reusable_bytes: u64,
    pub can_reclaim: bool,
}

/// Updated database storage stats and bytes released by `reclaim_database`.
#[derive(Debug, Clone, Copy, Serialize)]
pub struct DatabaseReclaimResult {
    pub database: DatabaseStorage,
    pub released_bytes: u64,
}

/// Caller-selected categories and file IDs to remove during a storage cleanup.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageSelection {
    pub purge: bool,
    pub cache: bool,
    pub recordings: bool,
    pub files: Vec<String>,
}

/// Two-phase preview token and estimated reclaimable bytes for a `StorageSelection`.
#[derive(Debug, Clone, Serialize)]
pub struct StorageCleanupPreview {
    pub token: String,
    pub file_bytes: u64,
    pub database_bytes: u64,
    pub file_count: usize,
    pub keeps_shared_history: bool,
    pub protection: Option<StorageProtection>,
}

/// Confirmation payload pairing a preview `token` with the exact `StorageSelection`.
#[derive(Debug, Clone, Deserialize)]
pub struct ConfirmStorageCleanup {
    pub token: String,
    pub selection: StorageSelection,
}

/// Lifecycle state of an asynchronous session storage cleanup operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StorageOperationState {
    Running,
    Completed,
    Failed,
}

/// Status and reclaimed-byte counts of a running or finished storage cleanup operation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StorageOperation {
    pub id: String,
    pub state: StorageOperationState,
    pub purge: bool,
    pub files_removed: usize,
    pub files_skipped: usize,
    pub file_bytes_removed: u64,
    pub database_bytes_removed: u64,
    pub keeps_shared_history: bool,
    pub detail: Option<String>,
}

/// Capability-scoped port for inspecting session disk usage, running cleanups,
/// and reclaiming SQLite database space.
#[derive(Clone)]
pub struct SessionStorage(pub(crate) Arc<dyn KernelBackend>);

impl SessionStorage {
    /// Lists session storage summaries along with Bot, shared, and database totals.
    pub async fn list(&self, query: SessionStorageQuery) -> Result<SessionStorageList> {
        self.0.storage_list(query).await
    }

    /// Returns the detailed storage breakdown and paginated files for `session`.
    pub async fn detail(
        &self,
        session: SessionId,
        query: SessionStorageDetailQuery,
    ) -> Result<SessionStorageDetail> {
        self.0.storage_detail(session, query).await
    }

    /// Returns the latest cleanup operation status for `session`, if any.
    pub async fn operation(&self, session: SessionId) -> Result<Option<StorageOperation>> {
        self.0.storage_operation(session).await
    }

    /// Computes a dry-run cleanup preview and confirmation token for `selection`.
    pub async fn preview(
        &self,
        session: SessionId,
        selection: StorageSelection,
    ) -> Result<StorageCleanupPreview> {
        self.0.storage_preview(session, selection).await
    }

    /// Executes a previously previewed storage cleanup after verifying its token.
    pub async fn confirm(
        &self,
        session: SessionId,
        confirmation: ConfirmStorageCleanup,
    ) -> Result<StorageOperation> {
        self.0.storage_confirm(session, confirmation).await
    }

    /// Runs database-level space reclamation (such as SQLite vacuum/checkpoint) when safe.
    pub async fn reclaim_database(&self) -> Result<DatabaseReclaimResult> {
        self.0.storage_reclaim_database().await
    }
}
