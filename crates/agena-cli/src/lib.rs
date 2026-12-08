//! # agena-cli
//!
//! Command-line presentation for Agena.
//!
//! This crate owns the process argument schema ([`AgenaCli`]), command
//! dispatch, and textual/JSON output formatting. Runtime construction remains
//! the responsibility of the app layer ([`agena_application`]).
//!
//! [`LaunchMode`] describes how a parsed CLI invocation should start: TUI,
//! RPC server, HTTP server, or a one-shot command.
//!
//! ## Architecture Position
//!
//! Command-line presentation and argument-parsing layer (see
//! [agena_docs](../agena_docs/index.html) for the full workspace map).
//!
//! - **Upstream (consumed by):** the `agena` product binary (`apps/agena`),
//!   which parses `AgenaCli` once and dispatches the resulting `LaunchMode` to
//!   TUI, HTTP server, JSON-RPC server, or one-shot command execution.
//! - **Downstream (depends on):**
//!   [agena_application](../agena_application/index.html),
//!   [agena_client](../agena_client/index.html),
//!   [agena_runtime](../agena_runtime/index.html),
//!   [agena_runtime_tools](../agena_runtime_tools/index.html),
//!   [agena_api](../agena_api/index.html),
//!   [agena_plugin_host](../agena_plugin_host/index.html), and
//!   [agena_mcp_server](../agena_mcp_server/index.html).
//! - **Boundary:** Owns Clap schemas, subcommand routing, and textual/JSON
//!   output formatting; leaves runtime bootstrapping and server hosting to
//!   `apps/agena`, [agena_runtime](../agena_runtime/index.html), and
//!   [agena_api_server](../agena_api_server/index.html).
//!
//! ## Quick Example
//!
//! ```text
//! # Launch the interactive terminal UI
//! agena
//!
//! # Run a one-shot prompt against the current workspace
//! agena exec "summarise the README"
//!
//! # List sessions or inspect resolved configuration
//! agena sessions list
//! agena config resolve --format json
//!
//! # Start the HTTP/WS/SSE server or expose tools over MCP stdio
//! agena server
//! agena mcp-server --workspace .
//! ```

pub mod cli;

pub use cli::*;
