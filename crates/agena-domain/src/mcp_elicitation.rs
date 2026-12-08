//! MCP server-initiated user elicitation requests and replies.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// Interactive elicitation request sent by an MCP server to collect user input or authorization.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum McpElicitation {
    Form {
        message: String,
        requested_schema: Value,
    },
    Url {
        message: String,
        url: String,
        elicitation_id: String,
    },
    DeviceAuth {
        message: String,
        verification_uri: String,
        user_code: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        verification_uri_complete: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        expires_in: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        interval: Option<u64>,
        #[serde(default)]
        elicitation_id: String,
    },
}

/// User decision in response to an `McpElicitation`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum McpElicitationAction {
    Accept,
    Decline,
    Cancel,
}

/// Reply payload returned to an MCP server for an elicitation request.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct McpElicitationReply {
    pub action: McpElicitationAction,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
}

impl McpElicitationReply {
    /// Creates a reply with the given `action` and no structured content.
    pub fn new(action: McpElicitationAction) -> Self {
        Self {
            action,
            content: None,
        }
    }

    /// Replaces `self` with `other` unless `self` is already `McpElicitationAction::Decline`.
    pub fn prefer(&mut self, other: Self) {
        if self.action != McpElicitationAction::Decline {
            *self = other;
        }
    }
}
