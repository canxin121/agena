use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// The kind of access being evaluated: read or write.
pub enum AccessKind {
    /// Read-only access.
    Read,
    /// Mutating write access.
    Write,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Selector for access kinds: matches read access, write access, or either.
pub enum AccessSelector {
    /// Matches only read operations.
    Read,
    /// Matches only write operations.
    Write,
    /// Matches both read and write operations.
    Any,
}

/// The kind of path access a plugin asks the host about, and the kind the host
/// classifies a declared path under.
///
/// It is the wire form of [`AccessKind`]: plugins describe a query or a
/// declared path with it, while policy evaluation works on `AccessKind`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum PathKind {
    /// Read-only path access.
    Read,
    /// Mutating path access.
    Write,
}

impl From<PathKind> for AccessKind {
    fn from(kind: PathKind) -> Self {
        match kind {
            PathKind::Read => Self::Read,
            PathKind::Write => Self::Write,
        }
    }
}

impl From<AccessKind> for PathKind {
    fn from(kind: AccessKind) -> Self {
        match kind {
            AccessKind::Read => Self::Read,
            AccessKind::Write => Self::Write,
        }
    }
}
