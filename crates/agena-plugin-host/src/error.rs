//! Host-side error types.

use thiserror::Error;

#[derive(Debug, Error)]
/// Error from the plugin host.
pub enum HostError {
    /// Plugin binary, transport, or registration failed before initialization.
    #[error("plugin `{plugin}` failed to load: {message}")]
    Load { plugin: String, message: String },
    /// Plugin failed during `meta/manifest`, `meta/init`, or web-asset initialization.
    #[error("plugin `{plugin}` failed during init: {message}")]
    Init { plugin: String, message: String },
    /// Plugin returned a structured protocol error during execution.
    #[error("plugin `{1}` returned error: {0}")]
    Plugin(#[source] crate::sdk::PluginError, String),
    /// Underlying transport error occurred while communicating with a plugin.
    #[error("transport error: {0}")]
    Transport(#[from] TransportError),
    /// Invalid host or plugin configuration.
    #[error("invalid plugin config: {0}")]
    Config(String),
    /// Primary host error accompanied by a secondary cleanup failure.
    #[error("{primary}; additionally, {cleanup_operation}: {cleanup_diagnostic}")]
    Cleanup {
        /// Original error that triggered cleanup.
        #[source]
        primary: Box<HostError>,
        /// Description of the cleanup step that failed.
        cleanup_operation: &'static str,
        /// Formatted error chain from the failed cleanup step.
        cleanup_diagnostic: String,
    },
}

impl HostError {
    pub(crate) fn with_cleanup_error(
        self,
        cleanup_operation: &'static str,
        cleanup_error: &(dyn std::error::Error + 'static),
    ) -> Self {
        Self::Cleanup {
            primary: Box::new(self),
            cleanup_operation,
            cleanup_diagnostic: agena_failure::diagnostic::format_error_chain(cleanup_error),
        }
    }
}

#[derive(Debug, Clone, Error)]
/// Error from a plugin transport.
pub enum TransportError {
    /// The transport request was cancelled before completion.
    #[error("transport cancelled")]
    Cancelled,
    /// The transport peer disconnected or closed its channel unexpectedly.
    #[error("transport disconnected: {0}")]
    Disconnected(String),
    /// The transport request exceeded its configured timeout budget.
    #[error("transport timeout: {0}")]
    Timeout(String),
    /// An in-process plugin or transport task panicked.
    #[error("transport panicked: {0}")]
    Panicked(String),
    /// An underlying OS or network I/O error occurred.
    #[error("io error: {0}")]
    Io(String),
    /// JSON-RPC framing, serialization, or protocol error.
    #[error("rpc error: {0}")]
    Rpc(String),
    /// Structured error returned by the plugin itself.
    #[error("plugin error: {0}")]
    Plugin(crate::sdk::PluginError),
}

impl From<std::io::Error> for TransportError {
    fn from(value: std::io::Error) -> Self {
        TransportError::Io(agena_failure::diagnostic::format_error_chain(&value))
    }
}

impl TransportError {
    pub(crate) fn disconnected(context: impl Into<String>) -> Self {
        Self::Disconnected(context.into())
    }

    pub(crate) fn disconnected_error(
        context: impl AsRef<str>,
        error: &(dyn std::error::Error + 'static),
    ) -> Self {
        Self::Disconnected(agena_failure::diagnostic::format_error_chain_with_context(
            context, error,
        ))
    }

    pub(crate) fn timeout_error(
        context: impl AsRef<str>,
        error: &(dyn std::error::Error + 'static),
    ) -> Self {
        Self::Timeout(agena_failure::diagnostic::format_error_chain_with_context(
            context, error,
        ))
    }

    pub(crate) fn panicked(payload: Box<dyn std::any::Any + Send>) -> Self {
        let message = if let Some(message) = payload.downcast_ref::<&str>() {
            (*message).to_owned()
        } else if let Some(message) = payload.downcast_ref::<String>() {
            message.clone()
        } else {
            format!("non-string panic payload of type {:?}", payload.type_id())
        };
        Self::Panicked(message)
    }
}

impl From<crate::sdk::PluginError> for TransportError {
    fn from(value: crate::sdk::PluginError) -> Self {
        if value.kind == crate::sdk::PluginErrorKind::Cancelled {
            TransportError::Cancelled
        } else {
            TransportError::Plugin(value)
        }
    }
}

impl From<serde_json::Error> for TransportError {
    fn from(value: serde_json::Error) -> Self {
        TransportError::Rpc(agena_failure::diagnostic::format_error_chain(&value))
    }
}
