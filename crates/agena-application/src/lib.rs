//! # agena-application
//!
//! Transport-free application service and use-case orchestration layer for Agena.
//!
//! Exposes the in-process `Application` handle consumed by the CLI, TUI, and
//! transport adapters (`agena-api-server`). HTTP routing, WebSocket/SSE
//! framing, terminal rendering, and process bootstrapping do not belong here.
//!
//! ## Architecture
//!
//! - `Application` & `ApplicationSessionServices`: Top-level in-process
//!   application facade coordinating sessions, workspaces, tools, plugins,
//!   skills, MCP connections/apps, Provider Studio, assistant/bot workflows,
//!   live subscriptions, and server control.
//! - `service`: Domain-scoped application services (`ApplicationService`) for
//!   sessions, execution, workspaces, Git, memory, permissions, and storage.
//! - `dispatch`: Unified `Command` / `Query` / stream dispatch layer shared
//!   across REST, WebSocket, and local frontends.
//! - `dto`: Application-layer view models and request/response DTOs.
//! - `provider_queries` & `provider_studio`: Model catalog queries, provider
//!   discovery, and Provider Studio draft validation/persistence.
//! - `session`, `pagination`, `filesystem_discovery`, `part_locale`, and
//!   `server_control`: Request mapping, cursor codecs, filesystem discovery,
//!   localized part labels, and runtime server-control ports.
//! - `ApplicationError`: Typed application failures separating user-safe
//!   problems from internal diagnostics.
//!
//! Chat history is modeled as per-session ordered parts rather than a global
//! runtime event log.
//!
//! ## Architecture Position
//!
//! Transport-free product use-case and application facade layer (see
//! [agena_docs](../agena_docs/index.html) for the workspace architecture).
//!
//! - **Upstream (consumed by):**
//!   [agena_api_server](../agena_api_server/index.html),
//!   [agena_cli](../agena_cli/index.html), and
//!   [agena_tui](../agena_tui/index.html).
//! - **Downstream (depends on):**
//!   [agena_runtime](../agena_runtime/index.html),
//!   [agena_storage](../agena_storage/index.html),
//!   [agena_api](../agena_api/index.html),
//!   [agena_domain](../agena_domain/index.html),
//!   [agena_plugin_host](../agena_plugin_host/index.html),
//!   [agena_mcp_client](../agena_mcp_client/index.html),
//!   [agena_mcp_server](../agena_mcp_server/index.html), and
//!   [agena_skills](../agena_skills/index.html).
//! - **Boundary:** Coordinates domain use cases, DTO projections, and unified
//!   command/query dispatch through `Application`; never owns HTTP/WS framing,
//!   terminal rendering, or process bootstrapping.
//!
//! ## Quick Example
//!
//! ```rust,no_run
//! use agena_application::{Application, ApplicationError};
//!
//! async fn inspect_session(app: &Application, session_id: i64) -> Result<(), ApplicationError> {
//!     if let Some(session) = app.service().get_session(session_id).await? {
//!         println!("session {:?} in workspace {:?}", session, app.workspace_root());
//!     }
//!     Ok(())
//! }
//! ```

mod application;
mod application_bridge;
mod application_live;
pub use application_live::{LiveItem, LiveSubscription};
mod application_archives;
mod application_config;
mod application_content;
mod application_conversations;
mod application_file_changes;
mod application_inline_ui;
mod application_mcp_apps;
pub use application_mcp_apps::mcp_app_view_error;
mod application_mcp_connections;
mod application_models;
mod application_parts;
mod application_plugins;
mod application_provider_studio;
mod application_sessions;
mod application_skills;
mod application_tools;
/// Unified command, query, management, and live-stream dispatch helpers.
pub mod dispatch;
/// Application-layer view models and frontend data-transfer objects.
pub mod dto;
mod error;
/// Workspace filesystem discovery and tree-listing utilities.
pub mod filesystem_discovery;
mod operation_io;
/// Cursor encoding and decoding helpers for paginated queries.
pub mod pagination;
/// Locale-aware label formatting for transcript parts.
pub mod part_locale;
/// Provider listing, AWS profile discovery, and model-catalog queries.
pub mod provider_queries;
/// Provider Studio draft assembly, validation, and atomic persistence.
pub mod provider_studio;
/// Server-control port abstractions for runtime management operations.
pub mod server_control;
/// Core `ApplicationService` use-case implementations (sessions, Git, memory, permissions, workspaces).
pub mod service;
/// Session request builders, run-option resolution, and input validation helpers.
pub mod session;

pub use application::model_catalog_source_kind_from_domain;
pub use application::{Application, ApplicationSessionServices};
pub use application_content::{ContentDelivery, ContentWatch};
pub use application_parts::OwnedToolPartsPage;
pub use error::ApplicationError;
pub use provider_queries::provider_model_resource_from_domain;

/// Validate public numeric identities before they cross the capability boundary.
pub(crate) fn kernel_session_id(
    id: i64,
) -> Result<agena_storage::kernel::SessionId, ApplicationError> {
    id.try_into()
        .map_err(|error| ApplicationError::bad_request_error(&error))
}
pub(crate) fn kernel_error(error: agena_storage::kernel::KernelError) -> ApplicationError {
    use agena_storage::kernel::KernelError;
    match error {
        KernelError::Invalid(_) => ApplicationError::bad_request_error(&error),
        KernelError::NotFound(_) | KernelError::Ownership => {
            ApplicationError::not_found_with_diagnostic("The resource was not found.", &error)
        }
        KernelError::Conflict(_)
        | KernelError::QueuePaused
        | KernelError::QueueOutOfOrder
        | KernelError::StaleAttempt
        | KernelError::PendingDelivery(_)
        | KernelError::ContentReset
        | KernelError::ContentGap { .. } => ApplicationError::conflict_with_diagnostic(
            "The resource changed. Refresh and retry.",
            &error,
        ),
        KernelError::Busy | KernelError::Closed => {
            ApplicationError::service_unavailable(error.to_string())
        }
        _ => ApplicationError::internal_error(&error),
    }
}
