//! Workspace file checkpoints captured automatically before project user turns,
//! enabling synchronized conversation + file rollback during session rewind.

use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

pub const MAX_SESSION_CHECKPOINTS: usize = 64;
pub const MAX_CHECKPOINT_DIFF_BYTES: usize = 256 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionCheckpointSummary {
    /// User message entry ID captured immediately before that turn executed.
    pub entry_id: i64,
    /// Git shadow tree OID representing the exact workspace state at that point.
    pub tree_oid: String,
    pub created_at_ms: i64,
    pub workspace_root: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionCheckpointListResponse {
    #[serde(default)]
    pub checkpoints: Vec<SessionCheckpointSummary>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct SessionCheckpointDiffResponse {
    pub entry_id: i64,
    pub tree_oid: String,
    pub files_changed: usize,
    pub insertions: usize,
    pub deletions: usize,
    pub diff: String,
    pub truncated: bool,
}
