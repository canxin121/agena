//! JSON-RPC app-server transport (feature-gated).

/// Wire protocol types and method name constants for the JSON-RPC 2.0 app server.
pub mod protocol;
mod server;

pub use server::{AppServer, AppServerBackend, AppServerError, serve_stdio};
