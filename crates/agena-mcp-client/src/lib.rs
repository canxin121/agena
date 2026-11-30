//! # agena-mcp-client
//!
//! MCP client wrapper built on top of the official Rust SDK (`rmcp`).
//!
//! Provides the MCP protocol types ([`protocol`]), connection management
//! ([`manager`]), OAuth login sessions ([`oauth`]), token storage
//! ([`token_store`]), and typed errors ([`McpError`] / [`McpResult`]).

pub mod apps;
pub mod credentials;
pub mod error;
mod http_transport;
mod legacy_app;
mod legacy_sse;
pub mod management;
pub mod manager;
pub mod oauth;
mod oauth_http;
pub mod protocol;
pub mod state_store;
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
pub use state_store::{InMemoryMcpStateStore, McpStateStore};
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
pub use token_store::{
    FileOAuthCredentialStore, FileTokenStore, MCP_SECRET_NAMESPACE, OAuthCredentialHealth,
    OAuthCredentialState, OAuthExpiryState, TokenStoreError,
};
