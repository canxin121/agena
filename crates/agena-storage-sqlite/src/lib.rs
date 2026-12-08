//! # agena-storage-sqlite
//!
//! Concrete SQLite and SeaORM implementations of Agena's storage and
//! session-kernel contracts.
//!
//! This crate owns the concrete database adapter. [`agena_storage`] remains the
//! backend-neutral contract crate and must not gain SeaORM types.
//!
//! ## Architecture
//!
//! - **Lifecycle & schema admission** ([`KernelDatabase`], [`is_memory_database`]):
//!   Acquires an exclusive `.owner-lock` file for on-disk databases, validates
//!   existing schemas in immutable read-only mode (plus a private recovery copy
//!   when WAL/journal logs exist), initializes the baseline schema on fresh
//!   files, enables WAL mode, and exposes a single-writer pool alongside up to
//!   four `query_only` reader pools (or a single private pool in memory mode).
//! - **Event-sourced session kernel** ([`SqliteKernel`], [`open_kernel_runtime`],
//!   [`open_acp_kernel`]): Implements the backend ports from `agena-storage`
//!   with serialized write transactions, byte-bounded read caching
//!   ([`ReadCacheSnapshot`]), and read/write diagnostics
//!   ([`KernelDiagnostics`], [`KernelMetricsSnapshot`]).
//! - **Write admission & transaction helpers** ([`acquire_write_permit`],
//!   [`acquire_write_lock`], [`run_transaction_effects`],
//!   [`run_transaction_app_effects`]): Serialize multi-statement SQLite writes
//!   and dispatch post-commit side effects without holding database locks.
//! - **Infrastructure repositories**: SQLite-backed implementations of domain
//!   and assistant storage traits on the shared connection pools:
//!   - [`SeaWorkspaceRepository`] — workspace path records and ID resolution.
//!   - [`SeaModelCatalogRepository`] — cached official model catalog snapshots.
//!   - [`SeaPermissionRuleRepository`] and [`SeaPermissionRuleTransactionWriter`]
//!     — scoped permission rules and atomic transaction upserts.
//!   - [`SqliteBotRepository`] — durable Bot identities and idempotency receipts.
//!   - [`SqliteCompanionRepository`] — assistant profiles and proactive reminders.
//!   - [`SqliteIntegrationRepository`] — integration bindings, inbox, and outbox.
//!   - [`ServerStateRepository`] — instance-scoped JSON state documents.
//!
//! The session-kernel schema enforces ownership, immutable content, and fact
//! invariants with foreign keys, checks, and transaction-scoped commands.
//!
//! ## Architecture Position
//!
//! See the workspace overview in [agena_docs](../agena_docs/index.html).
//!
//! - **Upstream callers**: Wired into runtime and application composition by
//!   [agena_runtime_session](../agena_runtime_session/index.html),
//!   [agena_runtime_tools](../agena_runtime_tools/index.html),
//!   [agena_runtime](../agena_runtime/index.html),
//!   [agena_application](../agena_application/index.html), and
//!   [agena_plugin_core](../agena_plugin_core/index.html).
//! - **Downstream dependencies**: Implements contracts from
//!   [agena_storage](../agena_storage/index.html) and depends on
//!   [agena_domain](../agena_domain/index.html),
//!   [agena_storage_layout](../agena_storage_layout/index.html),
//!   [agena_provider](../agena_provider/index.html),
//!   [agena_prompt_layers](../agena_prompt_layers/index.html),
//!   [agena_assistant](../agena_assistant/index.html),
//!   [agena_scheduler](../agena_scheduler/index.html),
//!   [agena_async](../agena_async/index.html), and
//!   [agena_failure](../agena_failure/index.html).
//!
//! ## Quick Example
//!
//! ```rust,no_run
//! use agena_storage_sqlite::{is_memory_database, open_kernel_runtime};
//!
//! async fn open_in_memory_kernel() -> Result<(), Box<dyn std::error::Error>> {
//!     let url = "sqlite::memory:";
//!     assert!(is_memory_database(url));
//!
//!     let kernel = open_kernel_runtime(url).await?;
//!     let _workspace_id = kernel.workspaces.ensure_id("/tmp/example-workspace").await?;
//!     let _instance_id = &kernel.instance_id;
//!     Ok(())
//! }
//! ```

mod bot_repository;
mod companion_repository;
mod connection;
mod kernel;
mod model_catalog_repository;
mod permission_rule_repository;
mod receipt_payload;
mod schema;
mod server_state_repository;
mod transaction;
mod workspace_repository;

pub use bot_repository::SqliteBotRepository;
pub use companion_repository::SqliteCompanionRepository;
pub use connection::{KernelDatabase, is_memory_database};
pub use kernel::{
    AcpLocalViewState, KernelDiagnostics, KernelMetricsSnapshot, ReadCacheSnapshot, SqliteKernel,
    open_acp_kernel, open_kernel_runtime,
};
pub use model_catalog_repository::SeaModelCatalogRepository;
pub use permission_rule_repository::{
    SeaPermissionRuleRepository, SeaPermissionRuleTransactionWriter,
};
pub use server_state_repository::ServerStateRepository;
pub use transaction::{
    acquire_write_lock, acquire_write_permit, is_sqlite_busy, is_write_admission_busy,
    run_transaction_app_effects, run_transaction_effects,
};
pub use workspace_repository::SeaWorkspaceRepository;

mod integration_repository;
pub use integration_repository::SqliteIntegrationRepository;
