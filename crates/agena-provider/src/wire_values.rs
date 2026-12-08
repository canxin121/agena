use serde::Deserialize;

#[derive(Debug, Deserialize, Clone)]
/// A chunk of a chat completion stream.
pub struct ChatStreamChunk {
    #[serde(default)]
    pub choices: Vec<ChatStreamChoice>,
    #[serde(default)]
    pub usage: Option<serde_json::Value>,
}
#[derive(Debug, Deserialize, Clone)]
/// A choice inside a chat stream chunk.
pub struct ChatStreamChoice {
    #[serde(default)]
    pub delta: Option<ChatStreamDelta>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub finish_reason: Option<String>,
}
#[derive(Debug, Deserialize, Clone)]
/// A delta inside a chat stream choice.
pub struct ChatStreamDelta {
    #[serde(default)]
    pub refusal: Option<String>,
    #[serde(default)]
    pub annotations: Option<Vec<serde_json::Value>>,
    #[serde(default)]
    pub content: Option<serde_json::Value>,
    #[serde(default)]
    pub reasoning_content: Option<serde_json::Value>,
    #[serde(default)]
    pub reasoning_details: Option<serde_json::Value>,
    #[serde(default)]
    pub reasoning_text: Option<serde_json::Value>,
    #[serde(default)]
    pub reasoning_opaque: Option<String>,
    #[serde(default)]
    pub tool_calls: Option<Vec<serde_json::Value>>,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
/// Kind of a Responses API tool event.
pub enum ResponsesToolEventKind {
    Added,
    Delta,
    Done,
}
#[derive(Debug, Clone)]
/// A tool event from the Responses API stream.
pub struct ResponsesToolEvent {
    pub kind: ResponsesToolEventKind,
    pub output_index: Option<usize>,
    pub item_id: Option<String>,
    pub call_id: Option<String>,
    pub namespace: Option<String>,
    pub name: Option<String>,
    pub arguments: Option<String>,
}
impl ResponsesToolEvent {
    /// Builds ordered stream-key candidates (`item:`, `idx:`, `call:`) for
    /// correlating this event inside `ToolStreamAccumulator`.
    pub fn stream_key_candidates(&self) -> Result<Vec<String>, String> {
        let mut keys = Vec::new();
        if let Some(value) = self.item_id.as_ref() {
            keys.push(format!("item:{value}"));
        }
        if let Some(value) = self.output_index {
            keys.push(format!("idx:{value}"));
        }
        if let Some(value) = self.call_id.as_ref() {
            keys.push(format!("call:{value}"));
        }
        if keys.is_empty() {
            return Err("returned tool event without item_id/output_index/call_id".into());
        }
        Ok(keys)
    }
}

/// Optional breakdown of the total cache-write token count by retention time.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct CacheWriteTokenDetails {
    #[serde(default, alias = "ephemeral_5m_input_tokens")]
    pub ttl_5m_tokens: Option<u64>,
    #[serde(default, alias = "ephemeral_1h_input_tokens")]
    pub ttl_1h_tokens: Option<u64>,
    #[serde(default, alias = "ephemeral_30m_input_tokens")]
    pub ttl_30m_tokens: Option<u64>,
    #[serde(default, alias = "ephemeral_12h_input_tokens")]
    pub ttl_12h_tokens: Option<u64>,
}

impl CacheWriteTokenDetails {
    /// Returns the saturating sum of all TTL-bucketed cache-write token counts.
    pub fn total(&self) -> u64 {
        [
            self.ttl_5m_tokens,
            self.ttl_1h_tokens,
            self.ttl_30m_tokens,
            self.ttl_12h_tokens,
        ]
        .into_iter()
        .flatten()
        .fold(0, u64::saturating_add)
    }
}
