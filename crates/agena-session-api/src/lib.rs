//! Session operation contract shared by every transport.
//!
//! `Command` and `Query` are the single declaration of what a client may do to
//! a session. REST, WebSocket and plugins all route into these two enums, so a
//! new operation is added once and every `match` over them must handle it.
//!
//! ## Modules
//!
//! - `commands` — Side-effectful `Command` operations and parameter structs.
//! - `queries` — Read-only `Query` operations and parameter structs.
//! - `resource` — Core wire projections for workspaces, sessions, runs,
//!   permissions, and server health/identity.
//! - `part` — Typed wire projections for transcript `PartResource` entries,
//!   tool calls, hooks, attachments, reasoning, and errors.
//! - `live` — On-demand `ToolDetailSection` loading, session part snapshots,
//!   live `SessionChangeResource` notifications, and ephemeral runtime signals.
//! - `interaction` — Pending interactive permission and user-input requests.
//! - `content` — Generic paged/range content resource read requests.
//! - `pagination` — Cursor-based pagination metadata and limit clamping.
//! - `extended_sessions` — Extended session capabilities (streaming, transfers,
//!   queued-message edits, file changes, inline UI, and metadata updates).
//! - `business` — Assistant, bot, integration, memory, and notification
//!   operations.
//! - `management` — Control-plane operations for settings, providers, auth,
//!   model catalog, MCP connections, skills, plugins, marketplace, and usage.
//! - `server_control` — Listener-owned MCP server control plane and OAuth
//!   status.
//! - `bridge` — In-process `SessionApiBackend` execution port shared across
//!   HTTP, native, and plugin callers.

pub mod bridge;
pub mod business;
pub mod commands;
pub mod content;
pub mod extended_sessions;
pub mod interaction;
pub mod live;
pub mod management;
pub mod pagination;
pub mod part;
pub mod queries;
pub mod resource;
pub mod server_control;

pub use commands::*;
pub use queries::*;
pub use resource::*;
