//! Wire projections for pending interactive requests.

use super::resource::{PermissionRequest, UserInputQuestion};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
/// A pending request for user input.
pub struct UserInputRequest {
    pub request_id: String,
    pub session_id: Option<i64>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub title: String,
    /// Optional Markdown body shown in the review dialog (the full plan
    /// document for plan-approval reviews; empty for other requests).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub body_markdown: String,
    #[serde(
        default,
        rename = "input_kind",
        skip_serializing_if = "String::is_empty"
    )]
    pub kind: String,
    /// Origin of the request: `Host` for the runtime's own `ask_user`, `Plugin`
    /// for third-party/tool asks.
    pub source: agena_domain::UserInputSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub auto_resolution_ms: Option<u64>,
    /// Durable presentation acknowledgement set when a client has shown this
    /// request to the user. Outstanding requests with `presented_at == null`
    /// must always be surfaced; presented-but-unanswered requests remain
    /// visible through persistent attention hints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presented_at: Option<DateTime<Utc>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<UserInputQuestion>,
    pub created_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
/// Kind of a pending interactive request.
pub enum PendingInteractiveRequestKind {
    Permission,
    UserInput,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "kind", rename_all = "snake_case")]
/// A pending interactive request: permission or user input.
pub enum PendingInteractiveRequest {
    Permission {
        #[serde(flatten)]
        request: PermissionRequest,
    },
    UserInput {
        #[serde(flatten)]
        request: UserInputRequest,
    },
}

impl PendingInteractiveRequest {
    /// Returns whether this request is a permission prompt or a user-input prompt.
    pub const fn kind(&self) -> PendingInteractiveRequestKind {
        match self {
            Self::Permission { .. } => PendingInteractiveRequestKind::Permission,
            Self::UserInput { .. } => PendingInteractiveRequestKind::UserInput,
        }
    }
    /// Returns the inner `PermissionRequest` if this is a permission prompt.
    pub const fn as_permission(&self) -> Option<&PermissionRequest> {
        match self {
            Self::Permission { request } => Some(request),
            Self::UserInput { .. } => None,
        }
    }
    /// Returns the inner `UserInputRequest` if this is a user-input prompt.
    pub const fn as_user_input(&self) -> Option<&UserInputRequest> {
        match self {
            Self::Permission { .. } => None,
            Self::UserInput { request } => Some(request),
        }
    }
    /// Returns the unique request identifier for this interactive prompt.
    pub fn request_id(&self) -> &str {
        match self {
            Self::Permission { request } => request.request_id.as_str(),
            Self::UserInput { request } => request.request_id.as_str(),
        }
    }
}

/// Serde helper returning `true` when a user-input answer map has no entries.
pub fn user_input_answers_is_empty(
    value: &std::collections::BTreeMap<String, Vec<String>>,
) -> bool {
    value.is_empty()
}
