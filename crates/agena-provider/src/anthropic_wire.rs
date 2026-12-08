//! Complete protocol records for Anthropic's Messages API.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::{AnthropicTextBlock, CopilotModelExtension};

/// Prefix used by CPA's Anthropic-compatible endpoint for model aliases.
///
/// The endpoint exposes models that are not Anthropic models through the
/// Messages protocol by prefixing `claude-fable-5-dd-` and reversing the
/// original model id. The alias is accepted by the gateway, but it is not a
/// useful Agena model identity: it makes the same model differ between the
/// OpenAI and Anthropic adapters and leaks a gateway-specific encoding into
/// Provider Studio and TUI routes.
const CPA_ANTHROPIC_MODEL_ALIAS_PREFIX: &str = "claude-fable-5-dd-";

/// Return the stable model id represented by a CPA Anthropic model alias.
///
/// Unknown Anthropic ids are returned unchanged. Keeping this conversion in
/// the provider contract crate lets discovery, configuration compatibility,
/// and concrete request adapters agree on the same model identity without
/// making the Web or TUI duplicate provider-specific parsing.
pub fn normalize_anthropic_model_id(model_id: &str) -> String {
    let Some(encoded) = model_id.strip_prefix(CPA_ANTHROPIC_MODEL_ALIAS_PREFIX) else {
        return model_id.to_owned();
    };
    if encoded.is_empty() {
        return model_id.to_owned();
    }

    encoded.chars().rev().collect()
}

#[derive(Debug, Serialize)]
/// Wire shape of an Anthropic Messages API request.
pub struct AnthropicMessagesRequest {
    pub model: String,
    pub max_tokens: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub system: Option<Vec<AnthropicTextBlock>>,
    pub messages: Vec<AnthropicMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tools: Option<Vec<Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stream: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub thinking: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output_config: Option<AnthropicOutputConfig>,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub stop_sequences: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_k: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_management: Option<Value>,
}

#[derive(Debug, Serialize)]
/// Wire shape of an Anthropic output config (effort).
pub struct AnthropicOutputConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<&'static str>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<AnthropicOutputFormat>,
}

#[derive(Debug, Serialize)]
/// Wire shape of a message inside an Anthropic request.
pub struct AnthropicMessage {
    pub role: String,
    pub content: Vec<AnthropicTextBlock>,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
/// Wire shape of an Anthropic model list response.
pub enum AnthropicModelListResponse {
    Wrapped { data: Vec<AnthropicModel> },
    Bare(Vec<AnthropicModel>),
}

impl AnthropicModelListResponse {
    /// Unwraps either a wrapped or bare Anthropic models response into its list of models.
    pub fn into_items(self) -> Vec<AnthropicModel> {
        match self {
            Self::Wrapped { data } | Self::Bare(data) => data,
        }
    }
}

#[derive(Debug, Deserialize)]
/// Wire shape of an Anthropic model entry.
pub struct AnthropicModel {
    pub id: String,
    #[serde(default, flatten)]
    pub copilot: CopilotModelExtension,
    #[serde(default)]
    pub display_name: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Deserialize)]
/// Wire shape of an Anthropic Messages API response.
pub struct AnthropicMessagesResponse {
    pub model: String,
    #[serde(default)]
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub content: Vec<AnthropicTextBlock>,
    #[serde(default)]
    pub usage: Option<AnthropicUsage>,
    #[serde(default)]
    pub context_management: Option<Value>,
}

#[derive(Debug, Deserialize, Default)]
/// Wire shape of Anthropic usage counters.
pub struct AnthropicUsage {
    #[serde(default)]
    pub input_tokens: Option<u64>,
    #[serde(default)]
    pub output_tokens: Option<u64>,
    #[serde(default)]
    pub output_tokens_details: Option<AnthropicOutputTokensDetails>,
    #[serde(default)]
    pub cache_creation_input_tokens: Option<u64>,
    #[serde(default)]
    pub cache_read_input_tokens: Option<u64>,
    #[serde(default)]
    pub cache_creation: Option<AnthropicCacheCreationUsage>,
    #[serde(default)]
    pub server_tool_use: Option<AnthropicServerToolUsage>,
    #[serde(default)]
    pub iterations: Option<Vec<AnthropicUsageIteration>>,
}

#[derive(Debug, Deserialize, Default)]
/// Wire shape of Anthropic output token details.
pub struct AnthropicOutputTokensDetails {
    #[serde(default)]
    pub thinking_tokens: Option<u64>,
}

#[derive(Debug, Deserialize, Default)]
/// Wire shape of Anthropic cache creation counters.
pub struct AnthropicCacheCreationUsage {
    #[serde(default)]
    pub ephemeral_1h_input_tokens: Option<u64>,
    #[serde(default)]
    pub ephemeral_5m_input_tokens: Option<u64>,
    #[serde(default, alias = "ttl_30m_tokens")]
    pub ephemeral_30m_input_tokens: Option<u64>,
    #[serde(default, alias = "ttl_12h_tokens")]
    pub ephemeral_12h_input_tokens: Option<u64>,
}

impl AnthropicCacheCreationUsage {
    /// Returns the sum of ephemeral cache-creation input tokens across all TTL tiers.
    pub fn total_input_tokens(&self) -> u64 {
        [
            self.ephemeral_1h_input_tokens,
            self.ephemeral_5m_input_tokens,
            self.ephemeral_30m_input_tokens,
            self.ephemeral_12h_input_tokens,
        ]
        .into_iter()
        .flatten()
        .fold(0, u64::saturating_add)
    }
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
/// Wire shape of an Anthropic SSE event.
pub enum AnthropicSseEvent {
    MessageStart {
        #[serde(default)]
        message: AnthropicSseMessage,
    },
    ContentBlockStart {
        #[serde(default)]
        index: Option<usize>,
        #[serde(default)]
        content_block: AnthropicTextBlock,
    },
    ContentBlockDelta {
        #[serde(default)]
        index: Option<usize>,
        #[serde(default)]
        delta: AnthropicSseDelta,
    },
    ContentBlockStop {
        #[serde(default)]
        index: Option<usize>,
    },
    MessageDelta {
        #[serde(default)]
        delta: AnthropicSseMessageDelta,
        #[serde(default)]
        usage: Option<AnthropicUsage>,
        #[serde(default)]
        message: Option<AnthropicSseMessage>,
    },
    MessageStop {
        #[serde(default)]
        usage: Option<AnthropicUsage>,
        #[serde(default)]
        message: Option<AnthropicSseMessage>,
    },
    Error {
        #[serde(default)]
        error: Value,
    },
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize, Default)]
/// Wire shape of an Anthropic SSE delta.
pub struct AnthropicSseDelta {
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub thinking: Option<String>,
    #[serde(default)]
    pub signature: Option<String>,
    #[serde(default)]
    pub partial_json: Option<String>,
    #[serde(default)]
    pub citation: Option<Value>,
    #[serde(default)]
    pub content: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
/// Wire shape of an Anthropic SSE message delta.
pub struct AnthropicSseMessageDelta {
    #[serde(default)]
    pub stop_reason: Option<String>,
}

#[derive(Debug, Deserialize, Default)]
/// Wire shape of an Anthropic SSE message.
pub struct AnthropicSseMessage {
    #[serde(default)]
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub usage: Option<AnthropicUsage>,
}

#[derive(Debug, Default)]
/// Accumulated state of an Anthropic tool call.
pub struct AnthropicToolCallState {
    pub id: String,
    pub name: String,
    /// Accumulated JSON arguments for one tool_use block. Structured-output
    /// requests surface this as the completion text, so it is tracked even
    /// though the stream only yields deltas.
    pub arguments: String,
}

#[derive(Debug, Serialize)]
/// Structured JSON schema output format configuration for Anthropic Messages requests.
pub struct AnthropicOutputFormat {
    #[serde(rename = "type")]
    pub kind: &'static str,
    pub schema: Value,
}

#[derive(Debug, Default, Deserialize)]
/// Counts of Anthropic server-side tool invocations billed on a response.
pub struct AnthropicServerToolUsage {
    #[serde(default)]
    pub web_search_requests: Option<u64>,
    #[serde(default)]
    pub web_fetch_requests: Option<u64>,
    #[serde(default)]
    pub code_execution_requests: Option<u64>,
}

impl AnthropicServerToolUsage {
    /// Returns the total number of server-side tool requests across all tool kinds.
    pub fn total_requests(&self) -> u64 {
        [
            self.web_search_requests,
            self.web_fetch_requests,
            self.code_execution_requests,
        ]
        .into_iter()
        .flatten()
        .fold(0, u64::saturating_add)
    }

    pub(crate) fn merged_with(self, older: Self) -> Self {
        Self {
            web_search_requests: self.web_search_requests.or(older.web_search_requests),
            web_fetch_requests: self.web_fetch_requests.or(older.web_fetch_requests),
            code_execution_requests: self
                .code_execution_requests
                .or(older.code_execution_requests),
        }
    }
}

#[derive(Debug, Deserialize)]
/// Per-iteration token usage breakdown reported by Anthropic responses.
pub struct AnthropicUsageIteration {
    #[serde(default, rename = "type")]
    pub kind: Option<String>,
    #[serde(default)]
    pub input_tokens: Option<u64>,
    #[serde(default)]
    pub output_tokens: Option<u64>,
    #[serde(default)]
    pub cache_creation_input_tokens: Option<u64>,
    #[serde(default)]
    pub cache_read_input_tokens: Option<u64>,
}
