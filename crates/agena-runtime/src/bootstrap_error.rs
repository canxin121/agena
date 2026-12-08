//! Stable error contract for runtime bootstrap.
//!
//! Concrete schema and adapter failures are mapped here at the composition
//! boundary so process entrypoints do not need a concrete composition error
//! type merely to start a runtime.

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Kind of a runtime bootstrap error.
pub enum RuntimeBootstrapErrorKind {
    Configuration,
    Database,
    Io,
    Internal,
}

impl std::fmt::Display for RuntimeBootstrapErrorKind {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(match self {
            Self::Configuration => "configuration",
            Self::Database => "database",
            Self::Io => "I/O",
            Self::Internal => "internal",
        })
    }
}

#[derive(Debug, Clone, thiserror::Error)]
#[error("runtime bootstrap {kind} error: {message}")]
/// Error bootstrapping the runtime.
pub struct RuntimeBootstrapError {
    pub kind: RuntimeBootstrapErrorKind,
    pub message: String,
}

impl RuntimeBootstrapError {
    /// Creates a bootstrap error with the specified category and diagnostic message.
    pub fn new(kind: RuntimeBootstrapErrorKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            message: message.into(),
        }
    }

    /// Creates a `Configuration` bootstrap error.
    pub fn configuration(message: impl Into<String>) -> Self {
        Self::new(RuntimeBootstrapErrorKind::Configuration, message)
    }

    /// Creates a `Database` bootstrap error.
    pub fn database(message: impl Into<String>) -> Self {
        Self::new(RuntimeBootstrapErrorKind::Database, message)
    }

    /// Creates an `Io` bootstrap error.
    pub fn io(message: impl Into<String>) -> Self {
        Self::new(RuntimeBootstrapErrorKind::Io, message)
    }

    /// Creates an `Internal` bootstrap error.
    pub fn internal(message: impl Into<String>) -> Self {
        Self::new(RuntimeBootstrapErrorKind::Internal, message)
    }

    /// Preserve every source when a typed error crosses the cloneable runtime
    /// bootstrap contract and therefore has to become diagnostic text.
    pub fn from_error(
        kind: RuntimeBootstrapErrorKind,
        error: &(dyn std::error::Error + 'static),
    ) -> Self {
        Self::new(kind, agena_failure::diagnostic::format_error_chain(error))
    }

    /// Preserve an operation label together with the complete source chain.
    pub fn from_error_with_context(
        kind: RuntimeBootstrapErrorKind,
        context: impl AsRef<str>,
        error: &(dyn std::error::Error + 'static),
    ) -> Self {
        Self::new(
            kind,
            agena_failure::diagnostic::format_error_chain_with_context(context, error),
        )
    }

    /// Creates a `Configuration` bootstrap error from an error's formatted source chain.
    pub fn configuration_error(error: &(dyn std::error::Error + 'static)) -> Self {
        Self::from_error(RuntimeBootstrapErrorKind::Configuration, error)
    }

    /// Creates a `Database` bootstrap error from an error's formatted source chain.
    pub fn database_error(error: &(dyn std::error::Error + 'static)) -> Self {
        Self::from_error(RuntimeBootstrapErrorKind::Database, error)
    }

    /// Creates an `Io` bootstrap error from an error's formatted source chain.
    pub fn io_error(error: &(dyn std::error::Error + 'static)) -> Self {
        Self::from_error(RuntimeBootstrapErrorKind::Io, error)
    }

    /// Creates an `Internal` bootstrap error from an error's formatted source chain.
    pub fn internal_error(error: &(dyn std::error::Error + 'static)) -> Self {
        Self::from_error(RuntimeBootstrapErrorKind::Internal, error)
    }
}
