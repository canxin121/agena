use agena_mcp_client::McpConnectionManager;

use super::{Arc, ToolExecutor};

impl ToolExecutor {
    /// Attaches an `McpConnectionManager` so MCP server tools can be discovered and executed.
    pub fn with_mcp_manager(mut self, manager: Option<Arc<McpConnectionManager>>) -> Self {
        self.mcp_manager = manager;
        self
    }

    /// Returns the attached `McpConnectionManager`, if configured.
    pub fn mcp_manager(&self) -> Option<&Arc<McpConnectionManager>> {
        self.mcp_manager.as_ref()
    }

    /// Returns `true` if the named MCP tool is registered and discoverable under current permissions.
    pub fn mcp_tool_available(&self, name: &str) -> bool {
        self.available_registered_tools().iter().any(|entry| {
            entry.canonical_name() == name && self.tool_is_discoverable_under_permission(entry)
        })
    }

    /// Releases any per-session MCP client resources associated with `session`.
    pub async fn release_session_mcp(&self, session: i64) {
        if let Some(manager) = &self.mcp_manager {
            manager.release_session(session).await;
        }
    }
}
