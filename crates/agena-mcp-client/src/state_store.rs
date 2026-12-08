//! Durable key-value JSON state storage hook for MCP client metadata
//! (versioned MCP skill consents and cross-process async MCP task state).

use std::collections::BTreeMap;
use std::sync::Mutex;

use crate::error::McpResult;

/// Asynchronous key-value JSON persistence interface for MCP client state.
#[async_trait::async_trait]
pub trait McpStateStore: Send + Sync {
    async fn get_json(&self, key: &str) -> McpResult<Option<String>>;
    async fn set_json(&self, key: &str, payload: String) -> McpResult<()>;
}

/// Process-local fallback used in standalone unit tests and ephemeral probes
/// when no durable SQLite instance state repository is attached.
#[derive(Default)]
pub struct InMemoryMcpStateStore {
    entries: Mutex<BTreeMap<String, String>>,
}

#[async_trait::async_trait]
impl McpStateStore for InMemoryMcpStateStore {
    async fn get_json(&self, key: &str) -> McpResult<Option<String>> {
        let map = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        Ok(map.get(key).cloned())
    }

    async fn set_json(&self, key: &str, payload: String) -> McpResult<()> {
        let mut map = self
            .entries
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        map.insert(key.to_owned(), payload);
        Ok(())
    }
}
