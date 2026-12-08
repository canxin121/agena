//! Backend-neutral persistence for small, instance-scoped application state.
//!
//! Values are serialized JSON documents. Credentials belong in SecretStore;
//! this repository shares the service instance's ordinary database lifecycle.

use std::path::Path;

use async_trait::async_trait;

/// Error returned by an `InstanceStateRepository` operation.
#[derive(Debug, thiserror::Error)]
pub enum InstanceStateError {
    /// Key failed format or namespace validation.
    #[error("invalid instance-state key: {0}")]
    InvalidKey(String),
    /// Underlying persistence failure.
    #[error("instance-state storage failed: {0}")]
    Backend(String),
}

/// Persistence port for small, instance-scoped JSON documents.
#[async_trait]
pub trait InstanceStateRepository: Send + Sync {
    /// Stable location of the owning instance database, for diagnostics and
    /// cache identity. In-memory instances expose a synthetic unique path.
    fn path(&self) -> &Path;

    /// Loads the serialized JSON payload stored under `key`, if present.
    async fn get_payload(&self, key: &str) -> Result<Option<String>, InstanceStateError>;

    /// Store one complete JSON document atomically. Identical writes are a
    /// no-op and preserve the value's update timestamp.
    async fn set_payload(&self, key: &str, payload: String) -> Result<(), InstanceStateError>;

    /// Remove one persisted JSON document if present.
    async fn delete_payload(&self, key: &str) -> Result<(), InstanceStateError> {
        self.set_payload(key, "null".to_owned()).await
    }
}
