//! Session-scoped model sampling requested by an MCP server.

use serde_json::{Map, Value};

use crate::Role;

/// Maximum input byte budget accepted for an MCP sampling request.
pub const MAX_INPUT_BYTES: usize = 128 * 1024;
/// Maximum output tokens permitted for an MCP sampling response.
pub const MAX_OUTPUT_TOKENS: u32 = 8192;
/// Maximum number of media blocks allowed in one sampling request.
pub const MAX_MEDIA_BLOCKS: usize = 8;
/// Maximum decoded byte size of a single media block in a sampling request.
pub const MAX_MEDIA_BLOCK_BYTES: usize = 4 * 1024 * 1024;
/// Maximum total byte size across all media blocks in a sampling request.
pub const MAX_MEDIA_TOTAL_BYTES: usize = 8 * 1024 * 1024;
/// Maximum number of tool definitions permitted in a sampling request.
pub const MAX_TOOLS: usize = 64;

/// Which MCP server context may be included during a sampling request.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum McpSamplingIncludeContext {
    #[default]
    None,
    ThisServer,
    AllServers,
}

/// Tool selection mode for an MCP sampling request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum McpSamplingToolChoice {
    Auto,
    Required,
    None,
}

/// Tool definition offered to the model during an MCP sampling request.
#[derive(Debug, Clone, PartialEq)]
pub struct McpSamplingTool {
    pub name: String,
    pub description: Option<String>,
    pub input_schema: Value,
}

/// Content block inside a `McpSamplingBlock::ToolResult`.
#[derive(Debug, Clone, PartialEq)]
pub enum McpSamplingToolResultBlock {
    Text(String),
    Image { mime_type: String, data: String },
    Audio { mime_type: String, data: String },
}

/// Single content block inside an `McpSamplingMessage`.
#[derive(Debug, Clone, PartialEq)]
pub enum McpSamplingBlock {
    Text(String),
    Image {
        mime_type: String,
        data: String,
    },
    Audio {
        mime_type: String,
        data: String,
    },
    ToolUse {
        id: String,
        name: String,
        input: Map<String, Value>,
    },
    ToolResult {
        tool_use_id: String,
        content: Vec<McpSamplingToolResultBlock>,
        is_error: bool,
    },
}

/// Normalized model sampling request submitted by an MCP server.
#[derive(Debug, Clone)]
pub struct McpSamplingRequest {
    pub messages: Vec<McpSamplingMessage>,
    pub system_prompt: Option<String>,
    pub include_context: McpSamplingIncludeContext,
    pub tools: Vec<McpSamplingTool>,
    pub tool_choice: Option<McpSamplingToolChoice>,
    pub max_tokens: u32,
    pub temperature: Option<f32>,
    pub stop_sequences: Vec<String>,
}

/// Single role-tagged message in an `McpSamplingRequest`.
#[derive(Debug, Clone)]
pub struct McpSamplingMessage {
    pub role: Role,
    pub content: Vec<McpSamplingBlock>,
}

/// Output content block returned in an `McpSamplingReply`.
#[derive(Debug, Clone, PartialEq)]
pub enum McpSamplingReplyBlock {
    Text(String),
    ToolUse {
        id: String,
        name: String,
        input: Map<String, Value>,
    },
}

/// Model completion returned to an MCP server in response to an `McpSamplingRequest`.
#[derive(Debug, Clone)]
pub struct McpSamplingReply {
    pub model: String,
    pub content: Vec<McpSamplingReplyBlock>,
    pub stop_reason: Option<String>,
}
