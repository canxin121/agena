//! # agena-client
//!
//! Official Rust client SDK for the Agena v2 API.
//!
//! ## Architecture
//!
//! - `http`: Primary `AgenaClient` REST/SSE client covering sessions,
//!   workspaces, providers, skills, MCP connections, assistant/bot profiles,
//!   integrations, inline UI, content pagination, and archive streaming.
//! - `ws`: Duplex WebSocket client (`WsClient`) for multiplexed live
//!   subscriptions (`Subscription`, `SubscriptionEvent`) and content watches.
//! - `error`: Typed client errors (`ClientError`) separating safe user-facing
//!   messages from verbatim operator diagnostics.
//! - `resolve_server_url`: Local server endpoint discovery helper backed by
//!   the runtime's `server.json` record.
//!
//! ## Architecture Position
//!
//! Official Rust SDK at the remote/local client boundary (see
//! [agena_docs](../agena_docs/index.html) for the workspace map).
//!
//! - **Upstream (consumed by):** [agena_cli](../agena_cli/index.html),
//!   [agena_tui](../agena_tui/index.html),
//!   [agena_testkit](../agena_testkit/index.html), and external Rust tools
//!   communicating with a running Agena server.
//! - **Downstream (depends on):** [agena_api](../agena_api/index.html) (shared
//!   v2 wire contracts, re-exported here),
//!   [agena_domain](../agena_domain/index.html),
//!   [agena_failure](../agena_failure/index.html), and
//!   [agena_storage_layout](../agena_storage_layout/index.html) (`server.json`
//!   endpoint discovery).
//! - **Boundary:** Talks exclusively to
//!   [agena_api_server](../agena_api_server/index.html) over HTTP/SSE/WebSocket;
//!   never links directly against [agena_runtime](../agena_runtime/index.html)
//!   or [agena_storage](../agena_storage/index.html).
//!
//! ## Quick Example
//!
//! ```rust,no_run
//! use agena_client::{AgenaClient, ClientError, SubscriptionEvent, resolve_server_url};
//!
//! async fn observe_session(session_id: i64) -> Result<(), ClientError> {
//!     let server = resolve_server_url(None);
//!     let client = AgenaClient::connect_server(&server, None, None).await?;
//!     let mut connection = client.connect_session(session_id).await?;
//!     while let Some(update) = connection.subscription.recv().await {
//!         match update? {
//!             SubscriptionEvent::Lagged(_) => {
//!                 connection = client.connect_session(session_id).await?;
//!             }
//!             update => println!("got update: {update:?}"),
//!         }
//!     }
//!     Ok(())
//! }
//! ```

mod discovery;
pub use discovery::resolve_server_url;

/// Typed client error hierarchy (`ClientError`).
pub mod error;
/// REST and SSE client implementation (`AgenaClient`) and stream handles.
pub mod http;
/// Duplex WebSocket client (`WsClient`) and multiplexed subscription handles.
pub mod ws;

pub use agena_api;
pub use error::ClientError;
pub use http::{
    AgenaClient, BtwSubscription, ContentSubscription, NotificationSubscription, SessionConnection,
};
pub use ws::{Subscription, SubscriptionEvent, WsClient};
