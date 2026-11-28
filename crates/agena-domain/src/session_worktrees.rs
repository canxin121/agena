use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};

/// Host cleanup policy for a session-owned Git or hook worktree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionWorktreeCleanupPolicy {
    /// Remove the checkout when it has no local changes or new commits (default).
    #[default]
    CleanIfUnmodified,
    /// Preserve the worktree checkout and branch after the session ends or is deleted.
    Keep,
    /// Remove the worktree checkout and branch even if modified or committed.
    Force,
}

impl SessionWorktreeCleanupPolicy {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::CleanIfUnmodified => "clean_if_unmodified",
            Self::Keep => "keep",
            Self::Force => "force",
        }
    }
}

impl fmt::Display for SessionWorktreeCleanupPolicy {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl FromStr for SessionWorktreeCleanupPolicy {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().as_str() {
            "clean_if_unmodified" | "clean-if-unmodified" | "clean" | "default" => {
                Ok(Self::CleanIfUnmodified)
            }
            "keep" | "retain" => Ok(Self::Keep),
            "force" | "always" => Ok(Self::Force),
            other => Err(format!(
                "invalid worktree cleanup policy {other:?}; expected clean_if_unmodified, keep, or force"
            )),
        }
    }
}

/// Request parameters for provisioning an isolated worktree for a session.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct SessionWorktreeRequest {
    /// Optional explicit worktree/branch name. When omitted, a unique name is generated.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Refresh `origin` refs before resolving the starting commit (`refs/remotes/origin/HEAD`).
    #[serde(default)]
    pub refresh_remote: bool,
    /// Cleanup policy applied when the worktree is released on completion or session deletion.
    #[serde(default)]
    pub cleanup_policy: SessionWorktreeCleanupPolicy,
}
