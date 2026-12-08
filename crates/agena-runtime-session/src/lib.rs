//! # agena-runtime-session
//!
//! Bounded session projections and supervised kernel execution services.
//!
//! This crate implements the session orchestration layer of the Agena runtime:
//! it owns the session model (`session::model`), submits typed kernel commands,
//! builds bounded completion requests, governs context budgets and compaction,
//! executes native and external-agent runs with tool invocation, hook
//! integration, permission handling, and task control.
//!
//! ## Runtime responsibilities & key entry points
//!
//! - [`SessionManager`] — supervised provider/tool effects using the one
//!   transactional session kernel and bounded history/content readers.
//!   Coordinates session lifecycle commands, multi-agent / team delegation,
//!   bot profile sessions, interactive permission and user-input replies,
//!   plugin hook callbacks, and host-invoked tool execution.
//! - **ACP external agent execution & hook integration** — `SessionManager`
//!   manages ACP (Agent Client Protocol) external agent lifecycles, scoped
//!   permission rules (`enable_acp_scope`, `acp_permission_rules`), MCP
//!   bridging, elicitation/sampling callbacks, and plugin lifecycle hooks
//!   (model hooks, tool before/after/failure hooks, and session-end broadcasts).
//! - [`RuntimeSessionManagerConfig`] — session-layer configuration and profile
//!   / permission / model-selection resolution.
//! - [`ContextGovernor`] — context window budgeting and compaction policy.
//! - [`SessionExecutionControl`] — durable execution cancellation and status.
//! - [`McpAppViews`] / [`McpAppServerTask`] — stateful MCP App view lifecycle
//!   and server-task coordination.
//! - [`AppError`] — the top-level application error type.
//!
//! The crate also re-exports [`config`], [`provider`], [`plugins`], and the
//! shared contracts (`authorization`, `identity`, `part`, `permission`,
//! `provider_state`).
//!
//! ## Architecture Position
//!
//! Session orchestration layer sitting between top-level runtime composition
//! and low-level execution primitives (see
//! [agena_docs](../agena_docs/index.html) for the workspace overview).
//!
//! - **Upstream (consumed by):** [agena_runtime](../agena_runtime/index.html)
//!   and, through runtime service traits,
//!   [agena_application](../agena_application/index.html).
//! - **Downstream (depends on):**
//!   [agena_runtime_tools](../agena_runtime_tools/index.html),
//!   [agena_runtime_provider](../agena_runtime_provider/index.html),
//!   [agena_runtime_plugins](../agena_runtime_plugins/index.html),
//!   [agena_plugin_host](../agena_plugin_host/index.html),
//!   [agena_storage](../agena_storage/index.html) /
//!   [agena_storage_sqlite](../agena_storage_sqlite/index.html),
//!   [agena_permission](../agena_permission/index.html),
//!   [agena_mcp_client](../agena_mcp_client/index.html),
//!   [agena_mcp_server](../agena_mcp_server/index.html), and
//!   [agena_domain](../agena_domain/index.html).
//! - **Layered Execution Model (Native Sessions, ACP External Agents & Plugin Hooks):**
//!   - *Native session execution:* `SessionManager` drives the transactional
//!     session kernel, `ContextGovernor` budgeting/compaction, provider
//!     streaming, and built-in/MCP tool loops.
//!   - *ACP external agents (Antigravity / Claude Code):* External agents run
//!     through the same supervised session boundary via Agent Client Protocol
//!     (ACP), sharing scoped permission rules, MCP bridging, and
//!     elicitation/sampling callbacks without bypassing durable session state.
//!   - *Plugin hooks:* Both native and ACP turns emit typed lifecycle hooks
//!     through [agena_plugin_host](../agena_plugin_host/index.html) (model
//!     hooks, tool before/after/failure hooks, and session-end broadcasts),
//!     keeping policy and observability orthogonal to execution backends.
//!
//! ## Quick Example
//!
//! ```rust,no_run
//! use agena_runtime_session::{
//!     SessionCreateRequest, SessionExecutionCommandError, SessionExecutionCommandService,
//! };
//!
//! async fn open_session(
//!     commands: &dyn SessionExecutionCommandService,
//! ) -> Result<i64, SessionExecutionCommandError> {
//!     let outcome = commands
//!         .create_session(SessionCreateRequest {
//!             profile: None,
//!             title: "Architecture review".to_owned(),
//!             auto_title: false,
//!             parent_session_id: None,
//!         })
//!         .await?;
//!     Ok(outcome.session_id)
//! }
//! ```

extern crate self as agena_runtime;

pub use agena_runtime_config as config;
pub use agena_runtime_contracts::{authorization, identity, part, permission, provider_state};
pub use agena_runtime_plugins as plugins;
pub use agena_runtime_provider as provider;
/// Re-exported built-in tool contracts, executors, and registries from `agena-runtime-tools`.
pub mod tool {
    pub use agena_runtime_tools::tool::*;
}

mod compaction_policy;
mod context_budget;
mod context_governor;
mod error;
mod guards;
mod installation_id;
mod mcp_app_views;
mod metrics;
mod periodic;
mod prompt_budget;
mod prompt_merge;
mod service_failure;
/// Session aggregate, transactional kernel bridge, `SessionManager`, and `SessionProcessor`.
pub mod session;
mod session_configuration;
mod session_execution_control;
mod session_execution_service;
mod session_maintenance;
mod session_plugin_command;
mod session_query_service;
mod session_requests;
mod session_tool_execution;
mod task_control;
mod usage_stats;
pub use session::model;

pub use agena_runtime_tools::{generated_image_artifact_path, project_state_dir};
pub use compaction_policy::*;
pub use context_budget::*;
pub use context_governor::ContextGovernor;
pub use error::AppError;
pub use guards::{AbortOnDrop, spawn_abortable, spawn_detached};
pub use installation_id::resolve_installation_id;
pub use mcp_app_views::{McpAppServerTask, McpAppServerTaskProtocol, McpAppViewError, McpAppViews};
pub use metrics::{
    RuntimeMetricsSnapshot, record_provider_call, record_provider_stream, record_tool_execution,
    runtime_metrics_snapshot, session_finished, session_started,
};
pub use periodic::{PeriodicControl, run_periodic};
pub use prompt_budget::*;
pub use prompt_merge::merge_system_prompts;
pub use session::{Session, SessionProcessor};
pub use session::{SessionManager, SessionScopeReconfiguration};
pub use session_configuration::RuntimeSessionManagerConfig;
pub use session_execution_control::*;
pub use session_execution_service::*;
pub use session_maintenance::*;
pub use session_plugin_command::*;
pub use session_query_service::*;
pub use session_requests::*;
pub use session_tool_execution::*;
pub use task_control::TaskControl;
pub use usage_stats::{UsageStatRecord, summarize_usage_records};

// Session-authorized immutable attachment reads for API presentation.
pub use session::kernel::media::{authorized_tool_attachment, read_managed_attachment};
