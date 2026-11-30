use agena_mcp_client::McpConnectionManager;

use super::{Arc, ToolExecutor};

impl ToolExecutor {
    pub fn with_mcp_manager(mut self, manager: Option<Arc<McpConnectionManager>>) -> Self {
        self.mcp_manager = manager;
        self
    }

    pub fn mcp_manager(&self) -> Option<&Arc<McpConnectionManager>> {
        self.mcp_manager.as_ref()
    }

    pub fn mcp_tool_available(&self, name: &str) -> bool {
        self.available_registered_tools().iter().any(|entry| {
            entry.canonical_name() == name && self.tool_is_discoverable_under_permission(entry)
        })
    }

    pub async fn release_session_mcp(&self, session: i64) {
        if let Some(manager) = &self.mcp_manager {
            manager.release_session(session).await;
        }
    }
}
