//! Request and response DTOs for lightweight side ("by-the-way") questions.

use serde::{Deserialize, Serialize};

use super::RunOptions;

/// Request payload for asking a lightweight side question within a session.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BtwRequest {
    pub question: String,
    #[serde(default)]
    pub options: RunOptions,
}

/// Coalesced, ordered answer snapshots. A disconnect cancels this question;
/// clients must never automatically replay this POST.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BtwAnswer {
    /// The question read from its committed user part. Absent before admission
    /// or when reporting an error that prevented submission.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question: Option<String>,
    pub text: String,
    pub done: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
