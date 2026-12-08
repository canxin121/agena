//! Anthropic Messages text/content wire values.
//!
//! These are provider protocol records shared by request projection and
//! response parsing. They deliberately carry no client, configuration, or
//! session dependency.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::PromptCacheControl;

/// A content block in the Anthropic Messages protocol.
#[derive(Debug, Serialize, Deserialize, Default)]
pub struct AnthropicTextBlock {
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thinking: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signature: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<AnthropicBinarySource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_use_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cache_control: Option<PromptCacheControl>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub is_error: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citations: Option<Vec<Value>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller: Option<Value>,
}

impl AnthropicTextBlock {
    /// Creates a plain-text Anthropic content block.
    pub fn text(text: impl Into<String>) -> Self {
        Self {
            kind: "text".to_owned(),
            text: Some(text.into()),
            ..Self::default()
        }
    }

    /// Creates an image Anthropic content block from `source`.
    pub fn image(source: AnthropicBinarySource) -> Self {
        Self {
            kind: "image".to_owned(),
            source: Some(source),
            ..Self::default()
        }
    }

    /// Creates a document Anthropic content block from `source`.
    pub fn document(source: AnthropicBinarySource) -> Self {
        Self {
            kind: "document".to_owned(),
            source: Some(source),
            ..Self::default()
        }
    }

    /// Creates a `tool_use` Anthropic content block with a serialized JSON input payload.
    pub fn tool_use(
        id: impl Into<String>,
        name: impl Into<String>,
        input_json: impl Into<String>,
    ) -> Self {
        Self {
            kind: "tool_use".to_owned(),
            id: Some(id.into()),
            name: Some(name.into()),
            input: Some(json_object_or_empty(input_json.into())),
            ..Self::default()
        }
    }

    /// Creates a `tool_result` Anthropic content block referencing `tool_use_id`.
    pub fn tool_result(tool_use_id: impl Into<String>, content: impl Into<String>) -> Self {
        Self {
            kind: "tool_result".to_owned(),
            tool_use_id: Some(tool_use_id.into()),
            content: Some(Value::String(content.into())),
            ..Self::default()
        }
    }

    /// Creates a `server_tool_use` Anthropic content block with structured JSON `input`.
    pub fn server_tool_use(id: impl Into<String>, name: impl Into<String>, input: Value) -> Self {
        Self {
            kind: "server_tool_use".to_owned(),
            id: Some(id.into()),
            name: Some(name.into()),
            input: Some(input),
            ..Self::default()
        }
    }

    /// Creates a `web_search_tool_result` Anthropic content block referencing `tool_use_id`.
    pub fn web_search_tool_result(tool_use_id: impl Into<String>, content: Value) -> Self {
        Self {
            kind: "web_search_tool_result".to_owned(),
            tool_use_id: Some(tool_use_id.into()),
            content: Some(content),
            ..Self::default()
        }
    }

    /// Creates a `compaction` Anthropic content block with optional summary text.
    pub fn compaction(content: Option<String>) -> Self {
        Self {
            kind: "compaction".to_owned(),
            content: content.map(Value::String),
            ..Self::default()
        }
    }
}

/// Base64 content source used by Anthropic image and document blocks.
#[derive(Debug, Serialize, Deserialize)]
pub struct AnthropicBinarySource {
    #[serde(rename = "type")]
    pub kind: String,
    pub media_type: String,
    pub data: String,
}

impl AnthropicBinarySource {
    /// Creates a base64-encoded Anthropic binary source with the given `media_type` and `data`.
    pub fn base64(media_type: impl Into<String>, data: impl Into<String>) -> Self {
        Self {
            kind: "base64".to_owned(),
            media_type: media_type.into(),
            data: data.into(),
        }
    }
}

fn json_object_or_empty(raw: String) -> Value {
    serde_json::from_str::<Value>(raw.as_str())
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| serde_json::json!({}))
}
