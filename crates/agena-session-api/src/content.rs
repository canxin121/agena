//! Generic resource reads; transport adapters use this same request contract.

use agena_domain::{ContentCursor, ContentId};
use serde::{Deserialize, Serialize};

/// Parameters for reading a bounded chunk of a content resource after an
/// optional cursor.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadContentParams {
    pub session_id: i64,
    pub resource_id: ContentId,
    pub after: Option<ContentCursor>,
    pub max_bytes: usize,
}

/// Parameters for reading a bounded UTF-8 text slice of a content resource from
/// an optional text position.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReadContentTextParams {
    pub session_id: i64,
    pub resource_id: ContentId,
    pub position: Option<agena_domain::ContentTextPosition>,
    pub max_bytes: usize,
}
