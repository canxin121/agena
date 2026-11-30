//! # agena-api
//!
//! Protocol crate for the Agena API. Defines the wire-format types shared
//! between the server (`agena-api-server`) and clients (`agena-client`,
//! third-party apps). **No transport**: this crate owns the message shapes,
//! envelopes, and resource projections; how they reach the wire (REST / WS /
//! SSE / Unix socket) is the server crate's job.
//!
//! ## Surface
//!
//! - `resource`: REST resource projections (`SessionResource`,
//!   `RunResource`, `WorkspaceResource`, …) — shared typed resources for
//!   the unified API surface so existing clients can be ported
//!   variant-for-variant.
//! - `commands`: Side-effectful operations the client can invoke
//!   (`Command::SubmitMessage`, `Command::CancelRun`, …). One enum, exhaustive,
//!   `#[serde(tag = "method", content = "params")]`.
//! - `client_command`: [`client_command::ClientCommandAction`] — the closed
//!   vocabulary a rendering client draws its locally executed command actions
//!   from. The declarations themselves are published by the server's command
//!   catalog; this only names what a client can run.
//! - `queries`: Read-only requests (list sessions, fetch message, etc.).
//! - `notifications`: Server → client part patches and ephemeral runtime
//!   signals plus subscription lifecycle notifications.
//! - `ws`: The duplex WebSocket envelope ([`ClientMessage`] / [`ServerMessage`]).
//! - `pagination`: Cursor-based page/cursor types.
//! - `subscribe`: [`SubscribeRequest`] (scope + kind filter + resume cursor)
//!   and [`SubscriptionId`] for multiplexing many subscriptions over one WS.
//!
//! ## Development contract
//!
//! - `pub const PROTOCOL_VERSION: u32 = 2;` is the failure-semantics contract.
//! - Server and clients are built against the same current contract.
//! - Breaking changes replace the current contract directly; no older
//!   protocol generations or downgrade behavior are retained.

pub mod client_command;
pub use agena_session_api::server_control;
pub use agena_session_api::{business, extended_sessions, management};
pub mod commands;
pub mod content;
pub mod error;
pub mod live;
pub mod mcp_apps;
pub mod mcp_connections;
pub mod notifications;
pub mod pagination;
pub mod part;
pub mod queries;
pub mod resource;
pub mod scope;
pub mod skills;
pub mod subscribe;
pub mod ws;

pub use error::ApiError;
pub use scope::Scope;

/// Fixed development wire contract. Do not increment this during development;
/// change server and clients together against the one current format.
pub const PROTOCOL_VERSION: u32 = 2;

pub mod assistant;
pub mod bot;
pub use agena_domain::agent_teams;
pub use agena_domain::session_checkpoints;

pub mod integrations;
