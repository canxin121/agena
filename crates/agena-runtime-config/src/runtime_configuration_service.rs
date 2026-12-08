//! Read-only configuration projection from a composed runtime.

use std::path::PathBuf;

use async_trait::async_trait;

#[derive(Debug, Clone)]
/// Snapshot of the effective runtime configuration.
pub struct RuntimeConfigurationSnapshot {
    pub config_path: PathBuf,
    pub config_found: bool,
    /// Workspace-local configuration resolution details. These are paths and
    /// provenance only, not concrete configuration-schema values.
    pub project_config_path: PathBuf,
    pub project_config_found: bool,
    pub applied_layers: Vec<String>,
    /// The resolved effective configuration is intentionally a JSON document:
    /// configuration is user-extensible and its public settings API is path
    /// based rather than a fixed record schema.
    pub effective_config: serde_json::Value,
    /// Complete resolved configuration document, including the stable `config`
    /// and `meta` sections used by read-only CLI diagnostics. This preserves
    /// resolution-layer evidence without exposing concrete configuration structs.
    pub configuration_document: serde_json::Value,
}

#[derive(Debug, Clone, thiserror::Error, PartialEq, Eq)]
#[error("runtime configuration projection failed: {message}")]
/// Error reading the runtime configuration snapshot.
pub struct RuntimeConfigurationError {
    message: String,
}

impl RuntimeConfigurationError {
    /// Creates a new configuration projection error with the given diagnostic message.
    pub fn new(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
        }
    }

    /// Creates a configuration projection error by formatting an error's full source chain.
    pub fn from_error(error: &(dyn std::error::Error + 'static)) -> Self {
        Self::new(agena_failure::diagnostic::format_error_chain(error))
    }
}

#[async_trait]
/// Service providing the effective runtime configuration.
pub trait RuntimeConfigurationService: Send + Sync {
    fn runtime_configuration(
        &self,
    ) -> Result<RuntimeConfigurationSnapshot, RuntimeConfigurationError>;
}
