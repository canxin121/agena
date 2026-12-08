//! # agena-mcp-client
//!
//! Model Context Protocol (MCP) client transport, session, and credential
//! management crate built on top of the official Rust SDK (`rmcp`).
//!
//! ## Architecture
//!
//! - `manager`: Multi-server connection lifecycle (`McpConnectionManager`),
//!   stdio and Streamable HTTP / legacy SSE / WebSocket transports, tool/resource/prompt
//!   invocation, reconnect supervision, MCP skills, and async task persistence.
//! - `protocol`: Wire-neutral MCP descriptors, tool-call payloads, resources,
//!   and prompt types.
//! - `oauth`, `token_store`, and `credentials`: OAuth 2.1 browser and device
//!   authorization flows (`McpOAuthSessionManager`), credential binding, and
//!   secret-store-backed bearer/OAuth token persistence (`FileTokenStore`,
//!   `FileOAuthCredentialStore`).
//! - `apps`: MCP Apps (`ui://`) metadata parsing, HTML resource extraction,
//!   and HMAC-signed session/tool-call bindings.
//! - `management`: Read-only connection catalog/detail projections and isolated
//!   connection probing.
//! - `state_store`: Durable JSON key-value persistence hook (`McpStateStore`)
//!   for MCP skill consents and cross-process async tasks.
//! - `error`: Typed client errors (`McpError` / `McpResult`) with safe
//!   user-facing projections.

/// MCP Apps (`ui://`) metadata helpers and HMAC-signed host bindings.
pub mod apps;
/// Credential-store naming and lookup helpers for MCP servers.
pub mod credentials;
/// Typed MCP client errors and result alias.
pub mod error;
mod http_transport;
mod legacy_app;
mod legacy_sse;
/// Connection catalog/detail projections and isolated connection probes.
pub mod management;
/// Multi-server MCP connection manager, transport policies, skills, and tasks.
pub mod manager;
/// OAuth 2.1 interactive and device-code login session orchestration.
pub mod oauth;
mod oauth_http;
/// Wire-neutral MCP protocol descriptors and request/response payloads.
pub mod protocol;
/// Durable JSON key-value state store trait and in-memory fallback.
pub mod state_store;
/// Secret-store-backed bearer and OAuth credential stores and health views.
pub mod token_store;
mod websocket;

pub use credentials::credential_store_name;
pub use error::{McpError, McpResult};
mod redaction;
pub use http_transport::McpHttpNetworkAuthorizer;
pub use manager::{
    ConnectedServer, HttpAuth, McpConnectionManager, McpConnectionObservation,
    McpCredentialConflict, McpCredentialState, McpElicitationHandler, McpHttpTransport,
    McpProgressUpdate, McpSandboxContext, McpServerAuthMode, McpServerStatus, McpToolPolicy,
    McpToolRisk, ReconnectPolicy, ServerSpec, StdioResourceDeclarations, TokenStore,
};
pub use manager::{
    McpSkill, McpSkillPage, McpSkillResources, build_mcp_skill_summary, extract_text_resource,
    mcp_skill_files, mcp_skill_metadata_from_frontmatter, sanitize_relative_skill_path,
};
pub use oauth::{
    McpOAuthDevicePollOutcome, McpOAuthRegistration, McpOAuthSessionManager, McpOAuthStart,
    oauth_credential_binding,
};
pub use protocol::{
    CallToolParams, CallToolResult, ContentBlock, GetPromptParams, GetPromptResult,
    ListPromptsResult, ListResourcesResult, ListToolsResult, PromptArgument, PromptDescriptor,
    PromptMessage, ReadResourceParams, ReadResourceResult, ResourceContents, ResourceDescriptor,
    ToolDescriptor,
};
pub use redaction::McpRedactions;
pub use state_store::{InMemoryMcpStateStore, McpStateStore};
pub use token_store::{
    FileOAuthCredentialStore, FileTokenStore, MCP_SECRET_NAMESPACE, OAuthCredentialHealth,
    OAuthCredentialState, OAuthExpiryState, TokenStoreError,
};
