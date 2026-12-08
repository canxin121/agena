//! # agena-api
//!
//! Transport-free wire-protocol crate for the Agena API.
//!
//! Defines the REST, WebSocket, and SSE protocol DTOs, command/query envelopes,
//! live stream payloads, and structured failure types shared between
//! `agena-api-server` and clients (`agena-client`, CLI, TUI, and external
//! integrations). Transport binding (HTTP routing, WebSocket upgrade, SSE
//! framing, Unix-socket IPC) lives in `agena-api-server`, not here.
//!
//! ## Architecture & Surface
//!
//! - `resource`: Typed REST resource projections (`SessionResource`,
//!   `RunResource`, `WorkspaceResource`, plugin/auth/model-catalog DTOs) shared
//!   across all frontends.
//! - `commands`: Exhaustive side-effectful operation envelope (`Command` /
//!   `CommandResult`, tagged by `"method"` and `"params"`).
//! - `queries`: Read-only query envelope (`Query` / `QueryResult`).
//! - `notifications` and `live`: Server-to-client part patches, ephemeral
//!   runtime signals, and bounded SSE/WS live stream frames.
//! - `ws`: Duplex WebSocket JSON-line envelope (`ws::ClientMessage` /
//!   `ws::ServerMessage`).
//! - `subscribe` and `scope`: Multiplexed subscription requests
//!   (`subscribe::SubscribeRequest`, `subscribe::SubscriptionId`) and routing
//!   scopes (`Scope`).
//! - `content` and `part`: Cursor-based content resource pagination and
//!   transcript part wire shapes.
//! - `client_command`: Closed vocabulary (`client_command::ClientCommandAction`)
//!   of locally executed slash-command actions published via the plugin catalog.
//! - `assistant`, `bot`, `integrations`, `mcp_apps`, `mcp_connections`, and
//!   `skills`: Domain-specific protocol DTOs for assistant/bot profiles,
//!   external integrations, MCP apps/connections, and skills.
//! - `error` and `pagination`: Structured failure envelope (`ApiError`) and
//!   cursor-based pagination types.
//!
//! ## Development contract
//!
//! - `PROTOCOL_VERSION` (`2`) identifies the structured failure-semantics wire
//!   contract.
//! - Server and clients are built against the same current contract.
//! - Breaking changes replace the current contract directly; no older
//!   protocol generations or downgrade behavior are retained.

/// Closed vocabulary of locally executed client command actions.
pub mod client_command;
pub use agena_session_api::server_control;
pub use agena_session_api::{business, extended_sessions, management};
/// Side-effectful command envelopes (`Command` / `CommandResult`).
pub mod commands;
/// Cursor-based content resource query and page wire types.
pub mod content;
/// Structured public failure envelope (`ApiError`).
pub mod error;
/// Bounded live-stream payloads for SSE and WebSocket delivery.
pub mod live;
/// Authenticated MCP App document and guest/server request DTOs.
pub mod mcp_apps;
/// MCP connection management and OAuth DTOs.
pub mod mcp_connections;
/// Server-to-client notification and runtime signal payloads.
pub mod notifications;
/// Cursor-based pagination request and metadata types.
pub mod pagination;
/// Wire representations of transcript parts and part patches.
pub mod part;
/// Read-only query envelopes (`Query` / `QueryResult`).
pub mod queries;
/// Typed REST resource projections shared across server and clients.
pub mod resource;
/// Routing and subscription scope identifiers.
pub mod scope;
/// Skill discovery, installation, and management DTOs.
pub mod skills;
/// Subscription request, filter, and identifier types.
pub mod subscribe;
/// Duplex WebSocket client/server message framing.
pub mod ws;

pub use error::ApiError;
pub use scope::Scope;

/// Fixed development wire contract. Do not increment this during development;
/// change server and clients together against the one current format.
pub const PROTOCOL_VERSION: u32 = 2;

/// Assistant configuration and profile DTOs.
pub mod assistant;
/// Bot profile, runtime status, and channel DTOs.
pub mod bot;
pub use agena_domain::agent_teams;
pub use agena_domain::session_checkpoints;

/// External integration configuration and status DTOs.
pub mod integrations;
