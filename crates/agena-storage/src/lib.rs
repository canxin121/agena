//! # agena-storage
//!
//! Backend-neutral storage contracts, session-kernel ports, and portable
//! workspace memory persistence shared across Agena application services and
//! storage adapters.
//!
//! This crate deliberately owns contracts and backend-agnostic primitives only;
//! concrete SQLite/SeaORM adapters live in `agena-storage-sqlite` so domain and
//! application crates never depend on database drivers.
//!
//! ## Architecture
//!
//! - [`kernel`] — capability-scoped session-kernel ports (`SessionCommands`,
//!   `ExecutorCommands`, `KernelReader`, `SessionStorage`), immutable history
//!   views, prompt manifests, streaming content handles, and change watches.
//! - [`backend`] — infrastructure-only `KernelBackend` SPI, `KernelPorts`
//!   composition, and checksummed immutable text/event block codecs.
//! - [`instance_state`] — instance-scoped JSON state persistence port.
//!
//! ## Repositories
//!
//! - [`MemoryRepository`] — durable workspace memory records, implemented on
//!   the local filesystem by [`MemoryStore`].
//! - [`BotRepository`] — stable instance Bot identities and idempotence receipts.
//! - [`WorkspaceRepository`] — workspace identity and path catalog.
//! - [`ModelCatalogRepository`] — atomic model-catalog cache snapshots.
//! - [`PermissionRuleRepository`] and [`PermissionRuleTransactionWriter`] —
//!   persisted permission rules and transactional upserts.
//!
//! ## Primitives
//!
//! - [`StorageConfig`] — resolves database URLs and parent directories from
//!   explicit configuration or the default storage layout.
//! - [`TransactionEffects`] — defers post-commit side effects until the
//!   surrounding database transaction commits.
//!
//! ## Architecture Position
//!
//! See the workspace overview in [agena_docs](../agena_docs/index.html).
//!
//! - **Upstream callers**: Implemented by
//!   [agena_storage_sqlite](../agena_storage_sqlite/index.html) and consumed by
//!   session/tool/runtime/application crates
//!   ([agena_runtime_session](../agena_runtime_session/index.html),
//!   [agena_runtime_tools](../agena_runtime_tools/index.html),
//!   [agena_runtime](../agena_runtime/index.html),
//!   [agena_application](../agena_application/index.html),
//!   [agena_api_server](../agena_api_server/index.html),
//!   [agena_cli](../agena_cli/index.html),
//!   [agena_plugin_core](../agena_plugin_core/index.html),
//!   [agena_plugin_workspace](../agena_plugin_workspace/index.html)).
//! - **Downstream dependencies**: Built on
//!   [agena_domain](../agena_domain/index.html),
//!   [agena_storage_layout](../agena_storage_layout/index.html),
//!   [agena_prompt_layers](../agena_prompt_layers/index.html), and
//!   [agena_failure](../agena_failure/index.html).
//!
//! ## Quick Example
//!
//! ```rust,no_run
//! use std::path::PathBuf;
//! use agena_storage::{StorageConfig, TransactionEffects};
//!
//! async fn bootstrap_storage() -> Result<(), Box<dyn std::error::Error>> {
//!     let config = StorageConfig {
//!         database_url: None,
//!         database_path: Some(PathBuf::from("/tmp/agena-instance.sqlite")),
//!     };
//!     let url = config.resolve_url()?;
//!     StorageConfig::ensure_parent(&url)?;
//!     let _location = StorageConfig::display_location(&url);
//!
//!     let mut effects = TransactionEffects::new();
//!     effects.push(async {});
//!     effects.run().await;
//!     Ok(())
//! }
//! ```

use std::future::Future;
use std::io;
use std::path::PathBuf;
use std::pin::Pin;

use agena_domain::{PermissionMode, PermissionScope};
use async_trait::async_trait;
use serde::{Deserialize, Serialize};

mod memory_metadata;
pub use memory_metadata::{
    MemoryKind, MemoryMetadata, MemoryOrigin, MemoryRevision, MemoryScope, MemorySource,
    MemoryStatus, MemoryWriteOptions, MemoryWriteSnapshot,
};
mod memory_store;
pub use memory_store::{MemoryStore, normalize_memory_name};

pub mod backend;
pub mod instance_state;
pub mod kernel;

/// Unified database storage configuration.
///
/// Resolves the SQLite database URL from (in priority order): an explicit
/// URL, a filesystem path, or the conventional user-local database path.
/// This is storage policy rather than Core runtime composition, so every
/// process bootstrapper can use it without importing runtime composition layers.
#[derive(Debug, Clone, Default)]
pub struct StorageConfig {
    /// Explicit SQLite connection URL; takes precedence over `database_path`.
    pub database_url: Option<String>,
    /// Explicit filesystem path to the SQLite database file.
    pub database_path: Option<PathBuf>,
}

#[derive(Debug, thiserror::Error)]
/// Error preparing storage configuration (for example creating the database directory).
pub enum StorageConfigError {
    /// Filesystem I/O failure while creating or inspecting the database directory.
    #[error("failed to prepare database directory: {0}")]
    Io(#[from] io::Error),
    /// Configured database path is not valid UTF-8.
    #[error("database path must be valid Unicode")]
    InvalidPath,
}

impl StorageConfig {
    /// Resolves the effective SQLite connection URL from explicit URL,
    /// configured path, or [`Self::default_path`].
    pub fn resolve_url(&self) -> Result<String, StorageConfigError> {
        if let Some(url) = self.database_url.as_deref() {
            return Ok(url.to_owned());
        }
        let path = self
            .database_path
            .clone()
            .unwrap_or_else(Self::default_path);
        let path = path.to_str().ok_or(StorageConfigError::InvalidPath)?;
        let encoded = urlencoding::encode(path)
            .replace("%2F", "/")
            .replace("%3A", ":");
        Ok(format!("sqlite://{encoded}?mode=rwc"))
    }

    /// Ensures the parent directory of a file-backed SQLite URL exists.
    /// In-memory URLs are a no-op.
    pub fn ensure_parent(url: &str) -> Result<(), StorageConfigError> {
        let Some(path) = sqlite_file_path(url) else {
            return Ok(());
        };
        if let Some(parent) = path.parent()
            && !parent.as_os_str().is_empty()
        {
            std::fs::create_dir_all(parent)?;
        }
        Ok(())
    }

    /// Returns the conventional user-local database file path from the active
    /// storage layout.
    pub fn default_path() -> PathBuf {
        agena_storage_layout::StorageLayout::current().database_path()
    }

    /// Formats a SQLite URL for diagnostics, redacting non-SQLite URLs to avoid
    /// leaking credentials.
    pub fn display_location(url: &str) -> String {
        sqlite_file_path(url)
            .map(|path| path.display().to_string())
            .unwrap_or_else(|| {
                if url.starts_with("sqlite:") {
                    url.to_owned()
                } else {
                    "<redacted>".to_owned()
                }
            })
    }
}

fn sqlite_file_path(url: &str) -> Option<PathBuf> {
    if url == "sqlite::memory:" {
        return None;
    }
    let raw = url.strip_prefix("sqlite://")?;
    let path = raw.split('?').next().unwrap_or(raw);
    (!path.is_empty() && path != ":memory:")
        .then(|| {
            urlencoding::decode(path)
                .ok()
                .map(|decoded| PathBuf::from(decoded.into_owned()))
        })
        .flatten()
}

type TransactionEffectFuture = Pin<Box<dyn Future<Output = ()> + Send>>;

/// Backend-neutral queue of effects that run only after the surrounding
/// transaction has committed. Database adapters own begin/commit/rollback;
/// this storage primitive owns the deferred-effect ordering contract.
pub struct TransactionEffects {
    effects: Vec<TransactionEffectFuture>,
}

impl TransactionEffects {
    /// Creates an empty post-commit effect queue.
    pub fn new() -> Self {
        Self {
            effects: Vec::new(),
        }
    }

    /// Appends an asynchronous effect to execute after transaction commit.
    pub fn push<F>(&mut self, effect: F)
    where
        F: Future<Output = ()> + Send + 'static,
    {
        self.effects.push(Box::pin(effect));
    }

    /// Runs all queued effects sequentially in FIFO registration order.
    pub async fn run(self) {
        for effect in self.effects {
            effect.await;
        }
    }
}

impl Default for TransactionEffects {
    fn default() -> Self {
        Self::new()
    }
}

/// Persisted permission rule shared by policy resolution and storage adapters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersistedPermissionRule {
    pub id: Option<i64>,
    pub created_at_ms: Option<i64>,
    pub updated_at_ms: Option<i64>,
    pub action_key: String,
    pub mode: PermissionMode,
    pub scope: PermissionScope,
    pub session_id: Option<i64>,
    pub workspace_id: Option<i64>,
    pub source: String,
    pub reason: Option<String>,
    pub operator: Option<String>,
    pub revoked_at_ms: Option<i64>,
    pub revoked_reason: Option<String>,
    pub revoked_by: Option<String>,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
/// Required header of a current-format memory document.
pub struct MemoryFrontmatter {
    pub schema_version: u32,
    pub name: String,
    pub description: String,
    /// Host revision makes metadata-only updates visible to document SHA checks.
    pub revision: u64,
}

#[derive(Debug, Clone)]
/// A memory document as stored on disk.
pub struct MemoryRecord {
    /// SHA-256 of the exact stored document, captured by the same read.
    pub sha256: String,
    pub file_name: String,
    pub path: PathBuf,
    pub frontmatter: MemoryFrontmatter,
    pub body: String,
    pub metadata: MemoryMetadata,
}

#[derive(Debug, thiserror::Error)]
/// Error reading or writing memory records.
pub enum MemoryError {
    /// Underlying filesystem I/O failure.
    #[error("io error: {0}")]
    Io(#[from] io::Error),
    /// Stored memory document violates schema, naming, or frontmatter invariants.
    #[error("malformed memory file `{path}`: {message}")]
    Malformed { path: PathBuf, message: String },
    /// YAML frontmatter parsing or serialization failure.
    #[error("yaml frontmatter error: {0}")]
    Yaml(#[from] serde_yaml::Error),
    /// Requested memory record does not exist.
    #[error("memory `{0}` not found")]
    NotFound(String),
}

/// Result alias for memory operations.
pub type MemoryResult<T> = Result<T, MemoryError>;

/// Provider-independent memory persistence port.
pub trait MemoryRepository: Send + Sync {
    /// Returns the root directory storing memory Markdown documents.
    fn directory(&self) -> PathBuf;
    /// Ensures the `MEMORY.md` navigation index exists and returns its path.
    fn ensure_index(&self) -> MemoryResult<PathBuf>;
    /// Lists paths referenced by an interrupted transaction journal awaiting recovery.
    fn pending_recovery_paths(&self) -> MemoryResult<Vec<PathBuf>>;
    /// Recovers an interrupted transaction if `allowed` authorizes every target path.
    fn recover_pending(&self, allowed: &dyn Fn(&std::path::Path) -> bool) -> MemoryResult<bool>;
    /// Lists all readable memory records, including inactive history.
    fn list(&self) -> MemoryResult<Vec<MemoryRecord>>;
    /// Loads a single memory record by canonical or raw name.
    fn get(&self, name: &str) -> MemoryResult<MemoryRecord>;
    /// Returns the lines of the `MEMORY.md` navigation index.
    fn index_lines(&self) -> MemoryResult<Vec<String>>;
    /// Deletes a single memory record after verifying its `expected` SHA-256 digest.
    fn forget_checked(&self, name: &str, expected: &str) -> MemoryResult<()>;
    /// Atomically deletes multiple memory records after verifying every revision digest.
    fn forget_many_checked(&self, records: &[MemoryRevision]) -> MemoryResult<()>;
    /// Creates or updates a memory record with optional revision check and write options.
    fn save_with_options(
        &self,
        entry: NewMemory,
        expected: Option<&str>,
        options: MemoryWriteOptions,
    ) -> MemoryResult<MemoryRecord>;
}

#[derive(Debug, thiserror::Error)]
/// Backend error from the workspace repository.
pub enum WorkspaceRepositoryError {
    /// Supplied workspace path failed validation.
    #[error("invalid workspace path: {0}")]
    InvalidPath(String),
    /// Underlying database or persistence error.
    #[error("workspace repository backend error: {0}")]
    Backend(String),
}

/// One Bot identity record. Persona is presentation, never authority.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BotRecord {
    pub id: uuid::Uuid,
    pub name: String,
    /// Trimmed and case-folded name used for active-name uniqueness.
    pub name_folded: String,
    pub instructions: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_profile: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub prompt_ids: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub publish_prompts: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub avatar: Option<String>,
    pub revision: i64,
    pub archived: bool,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

/// A Bot identity paired with its pinned local conversation session ID, if any.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BotWithLocalSession {
    pub record: BotRecord,
    pub local_session_id: Option<i64>,
}

#[derive(Debug, thiserror::Error)]
/// Backend error from the Bot repository.
pub enum BotRepositoryError {
    #[error("invalid Bot input: {0}")]
    Invalid(String),
    #[error("an active Bot already uses this name")]
    NameTaken,
    #[error("Bot revision or archive state changed")]
    Conflict,
    #[error("finish running and queued Bot conversations before changing its agent profile")]
    AgentProfileBusy,
    #[error("the Bot was not found")]
    NotFound,
    #[error("the Bot registry limit was reached")]
    Capacity,
    #[error("request key was reused with different input")]
    ReplayedInput,
    #[error("Bot repository backend error: {0}")]
    Backend(String),
}

/// Provider-independent persistence port for stable instance Bot identities.
///
/// A Bot has no single bound conversation: its local conversations and its chat
/// conversations are ordinary sessions carrying `owner.bot`, resolved by the
/// session manager. Profile metadata and avatar changes commit atomically under
/// the same revision compare-and-set, so two clients editing the same Bot cannot
/// overwrite each other. Request receipts preserve idempotent command results.
#[async_trait]
pub trait BotRepository: Send + Sync {
    /// Insert a Bot identity. Returns `NameTaken` when an active Bot already
    /// uses the folded name.
    async fn create(&self, record: &BotRecord) -> Result<BotRecord, BotRepositoryError>;

    /// Replace name, folded name, instructions, avatar and revision when `revision`
    /// still matches and the Bot is active.
    async fn update(
        &self,
        record: &BotRecord,
        expected_revision: i64,
    ) -> Result<BotRecord, BotRepositoryError>;

    /// Mark a Bot archived when `revision` still matches.
    async fn archive(
        &self,
        id: uuid::Uuid,
        expected_revision: i64,
        now_ms: i64,
    ) -> Result<BotRecord, BotRepositoryError>;

    /// Fetches one Bot record by its stable UUID.
    async fn get(&self, id: uuid::Uuid) -> Result<BotRecord, BotRepositoryError>;

    /// Returns the Bot's configured agent profile name, or `Ok(None)` if not found.
    async fn agent_profile(&self, id: uuid::Uuid) -> Result<Option<String>, BotRepositoryError> {
        match self.get(id).await {
            Ok(record) => Ok(record.agent_profile),
            Err(BotRepositoryError::NotFound) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Active Bots in creation order, or every Bot when `include_archived`.
    async fn list(
        &self,
        include_archived: bool,
    ) -> Result<Vec<BotWithLocalSession>, BotRepositoryError>;

    /// Returns the earliest active Bot and its local session, if one exists.
    async fn first_active(&self) -> Result<Option<BotWithLocalSession>, BotRepositoryError>;

    /// Returns the total number of persisted Bot records.
    async fn count(&self) -> Result<u64, BotRepositoryError>;

    /// Idempotence receipts for Bot operations, keyed by `request_key`.
    async fn receipt(&self, key: &str, input: &str) -> Result<Option<String>, BotRepositoryError>;
    /// Persists an idempotence receipt for a completed Bot operation.
    async fn save_receipt(
        &self,
        key: &str,
        input: &str,
        result: &str,
    ) -> Result<(), BotRepositoryError>;
}

/// Provider-independent persistence port for workspace identity resolution.
#[async_trait]
pub trait WorkspaceRepository: Send + Sync {
    /// Registers a new workspace directory path and returns its stored record.
    async fn create(&self, path: String) -> Result<WorkspaceRecord, WorkspaceRepositoryError>;

    /// Updates the canonical path of an existing workspace.
    async fn update_path(
        &self,
        workspace_id: i64,
        path: String,
    ) -> Result<Option<WorkspaceRecord>, WorkspaceRepositoryError>;

    /// Deletes a workspace record by ID, returning the removed record if present.
    async fn delete(
        &self,
        workspace_id: i64,
    ) -> Result<Option<WorkspaceRecord>, WorkspaceRepositoryError>;

    /// Fetches a workspace record by ID.
    async fn get(
        &self,
        workspace_id: i64,
    ) -> Result<Option<WorkspaceRecord>, WorkspaceRepositoryError>;

    /// List project workspaces. Bot-only execution directories stay addressable
    /// through `get` and `path_by_id`, but do not belong to the project catalog.
    async fn list(
        &self,
        query: WorkspaceListQuery,
    ) -> Result<Vec<WorkspaceRecord>, WorkspaceRepositoryError>;

    /// Resolves the stored filesystem path for a workspace ID.
    async fn path_by_id(
        &self,
        workspace_id: i64,
    ) -> Result<Option<String>, WorkspaceRepositoryError>;

    /// Looks up a workspace ID by its canonical filesystem path.
    async fn lookup_id(
        &self,
        workspace_path: &str,
    ) -> Result<Option<i64>, WorkspaceRepositoryError>;

    /// Returns the existing workspace ID for `workspace_path`, creating one if absent.
    async fn ensure_id(&self, workspace_path: &str) -> Result<i64, WorkspaceRepositoryError>;
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// A stored workspace (id, path, timestamps).
pub struct WorkspaceRecord {
    pub id: i64,
    pub path: String,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Default)]
/// Query for listing workspaces.
pub struct WorkspaceListQuery {
    pub offset: u64,
    pub search: Option<String>,
    pub before_updated_at_ms: Option<i64>,
    pub before_id: Option<i64>,
    pub limit: u64,
}

/// Raw persisted model-catalog cache value. The provider/domain-specific
/// document is intentionally opaque JSON at this storage boundary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ModelCatalogCacheRecord {
    pub fetched_at_unix_ms: i64,
    pub source: String,
    pub document: serde_json::Value,
}

#[derive(Debug, thiserror::Error)]
/// Backend error from the model catalog repository.
pub enum ModelCatalogRepositoryError {
    #[error("model catalog repository backend error: {0}")]
    Backend(String),
    #[error("model catalog cache serialization error: {0}")]
    Serde(#[from] serde_json::Error),
}

/// Persistence port for the model-catalog cache.
///
/// `write_cache` replaces one complete logical snapshot: implementations must
/// make the catalog entry rows and its snapshot metadata visible as one
/// atomic update. A failed write must not expose a partially replaced cache to
/// a concurrent reader. The port deliberately keeps the document opaque so
/// that this transaction guarantee does not leak SeaORM or core model types.
#[async_trait]
pub trait ModelCatalogRepository: Send + Sync {
    /// Reads the latest cached model-catalog snapshot, if one has been stored.
    async fn read_cache(
        &self,
    ) -> Result<Option<ModelCatalogCacheRecord>, ModelCatalogRepositoryError>;

    /// Atomically replaces the cached model-catalog snapshot.
    async fn write_cache(
        &self,
        record: &ModelCatalogCacheRecord,
    ) -> Result<(), ModelCatalogRepositoryError>;
}

/// Stable permission-rule row exposed by persistence adapters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PermissionRuleRecord {
    pub id: i64,
    pub action_key: String,
    pub mode: String,
    pub scope: String,
    pub session_id: Option<i64>,
    pub workspace_id: Option<i64>,
    pub source: String,
    pub reason: Option<String>,
    pub operator: Option<String>,
    pub revoked_at_ms: Option<i64>,
    pub revoked_reason: Option<String>,
    pub revoked_by: Option<String>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}

#[derive(Debug, Clone, Default)]
/// Query for listing permission rules.
pub struct PermissionRuleListQuery {
    pub search: Option<String>,
    pub workspace_id: Option<i64>,
    pub before_updated_at_ms: Option<i64>,
    pub before_id: Option<i64>,
    pub limit: u64,
}

/// Bounds a multi-rule mutation to one configuration layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PermissionRuleBatchScope {
    pub scope: PermissionScope,
    pub workspace_id: Option<i64>,
    pub session_id: Option<i64>,
}

#[derive(Debug, thiserror::Error)]
/// Backend error from the permission rule repository.
pub enum PermissionRuleRepositoryError {
    #[error("invalid permission rule: {0}")]
    InvalidInput(String),
    #[error("permission rule repository backend error: {0}")]
    Backend(String),
}

/// Writes permission rules inside a transaction supplied by the concrete
/// persistence adapter. The storage contract deliberately keeps the
/// transaction type generic so it does not expose a database implementation.
#[async_trait]
pub trait PermissionRuleTransactionWriter<Transaction>: Send + Sync {
    /// Inserts or updates a permission rule inside `transaction`, returning
    /// `(record, created)`.
    async fn upsert_in_transaction(
        &self,
        transaction: &Transaction,
        rule: &PersistedPermissionRule,
    ) -> Result<(PermissionRuleRecord, bool), PermissionRuleRepositoryError>;
}

/// Persistence port for querying, mutating, and resolving permission rules.
#[async_trait]
pub trait PermissionRuleRepository: Send + Sync {
    /// Lists permission rules matching pagination and filter criteria.
    async fn list(
        &self,
        query: PermissionRuleListQuery,
    ) -> Result<Vec<PermissionRuleRecord>, PermissionRuleRepositoryError>;

    /// Fetches a single permission rule by ID.
    async fn get(
        &self,
        rule_id: i64,
    ) -> Result<Option<PermissionRuleRecord>, PermissionRuleRepositoryError>;

    /// Inserts or updates a permission rule, returning `(record, created)`.
    async fn upsert(
        &self,
        rule: &PersistedPermissionRule,
    ) -> Result<(PermissionRuleRecord, bool), PermissionRuleRepositoryError>;

    /// Replaces an existing permission rule by ID.
    async fn replace(
        &self,
        rule_id: i64,
        rule: &PersistedPermissionRule,
    ) -> Result<Option<PermissionRuleRecord>, PermissionRuleRepositoryError>;

    /// Soft-revokes a permission rule while preserving audit metadata.
    async fn revoke(
        &self,
        rule_id: i64,
        revoked_reason: Option<String>,
        revoked_by: Option<String>,
    ) -> Result<Option<PermissionRuleRecord>, PermissionRuleRepositoryError>;

    /// Permanently deletes a permission rule by ID.
    async fn delete(
        &self,
        rule_id: i64,
    ) -> Result<Option<PermissionRuleRecord>, PermissionRuleRepositoryError>;

    /// Delete selected rules that still belong to the requested scope.
    async fn delete_many(
        &self,
        rule_ids: &[i64],
        scope: PermissionRuleBatchScope,
    ) -> Result<Vec<PermissionRuleRecord>, PermissionRuleRepositoryError>;

    /// Apply one decision to selected rules that still belong to the requested scope.
    async fn set_mode_many(
        &self,
        rule_ids: &[i64],
        mode: PermissionMode,
        scope: PermissionRuleBatchScope,
    ) -> Result<Vec<PermissionRuleRecord>, PermissionRuleRepositoryError>;

    /// Resolves active permission rules applicable to `action_key` in the given context.
    async fn resolve(
        &self,
        action_key: &str,
        session_id: Option<i64>,
        workspace_id: Option<i64>,
    ) -> Result<Vec<PersistedPermissionRule>, PermissionRuleRepositoryError>;

    /// Load every non-revoked rule visible to a session in one query.
    /// The session runtime caches this snapshot and invalidates it on writes.
    async fn resolve_snapshot(
        &self,
        session_id: Option<i64>,
        workspace_id: Option<i64>,
    ) -> Result<Vec<PersistedPermissionRule>, PermissionRuleRepositoryError>;
}

/// Filesystem location contract for workspace-scoped memory documents.
pub struct MemoryDir {
    path: PathBuf,
    index_path: PathBuf,
}

impl MemoryDir {
    /// Derives the workspace-scoped memory and index directories for `workspace_root`.
    pub fn from_workspace(workspace_root: &std::path::Path) -> Self {
        let layout = agena_storage_layout::StorageLayout::current();
        Self {
            path: layout.memory_dir(workspace_root),
            index_path: layout.memory_index_dir(workspace_root),
        }
    }

    /// Returns the memory documents directory path.
    pub fn path(&self) -> &std::path::Path {
        &self.path
    }

    /// Returns the path to the `MEMORY.md` navigation entrypoint.
    pub fn entrypoint(&self) -> PathBuf {
        self.path.join("MEMORY.md")
    }

    /// Returns the auxiliary search-index directory path.
    pub fn index_dir(&self) -> PathBuf {
        self.index_path.clone()
    }

    /// Ensures the memory directory exists with private permissions.
    pub fn ensure_exists(&self) -> io::Result<()> {
        agena_storage_layout::secure_directory(&self.path)
    }
}

#[derive(Debug, Clone)]
/// Input for creating a new memory record.
pub struct NewMemory {
    pub name: String,
    pub description: String,
    pub kind: MemoryKind,
    pub body: String,
}
