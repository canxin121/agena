//! Typed public projections for message-part detail.
//!
//! These are deliberately protocol-owned values. They describe what a client
//! can render, rather than exposing the session runtime's message-part
//! implementation or its persistence representations.

use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::resource::{PartAttachment, PartSkillReference};

fn is_false(value: &bool) -> bool {
    !*value
}

/// One timeline entry as exposed by the public API.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Default)]
pub struct PartResource {
    /// Display-only embeds for an assistant text body; absent on user input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_ui: Option<agena_domain::InlineUiReferences>,
    pub part_id: i64,
    pub kind: String,
    /// The real entry also establishes a stable message boundary.
    #[serde(default)]
    pub message_boundary: bool,
    pub role: String,
    /// Persisted sender identity on user-message boundaries.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<Box<agena_domain::MessageAuthor>>,
    /// Transport and conversation the user message arrived through.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub origin: Option<Box<agena_domain::MessageOrigin>>,
    pub state: String,
    /// Run-level execution state for a message boundary. Content parts keep
    /// their own state, so a failed run can still contain completed reasoning.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_state: Option<String>,
    pub content: Value,
    /// An omitted section is unloaded. A listed section may have an empty or
    /// null value; its revision identifies the exact facts it was derived from.
    pub sections: Vec<LoadedPartSection>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presentation: Option<agena_domain::PartDocument>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    pub visibility: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<i64>,
    /// User input owning this entry, independent of physical append order.
    /// A later queued input can be persisted before an earlier reply starts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<i64>,
    pub origin_session_id: i64,
    pub revision: i64,
    pub started_at_ms: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at_ms: Option<i64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
    /// Optional presentation ordinal. History actions always use the real
    /// entry identity; a bounded history page need not compute a global rank.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_message_ordinal: Option<u64>,
}

impl PartResource {
    /// Returns `true` when this part establishes a durable message boundary.
    pub fn is_message_boundary(&self) -> bool {
        self.message_boundary
    }
}

/// Records one tool-detail section loaded on a `PartResource` and the part
/// revision it was derived from.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct LoadedPartSection {
    pub section: super::live::ToolDetailSection,
    pub revision: i64,
}

/// Execution state for a message part, operation, or interactive request.
///
/// The canonical definition is [`agena_domain::ExecutionStatus`]; the API
/// re-exports it so wire clients and every server layer share one enum.
pub use agena_domain::ExecutionStatus as PartExecutionStatusResource;

/// Detail variants that are safe to expose independently of a runtime
/// implementation. Additional variants are added alongside their complete,
/// typed request and tool-result contracts.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PartDetailResource {
    /// Plain or synthetic text content.
    Text(TextPartResource),
    /// Model reasoning summary, raw chain-of-thought, or encrypted payload.
    Reasoning(ReasoningPartResource),
    /// One or more media or file attachments.
    Attachment(AttachmentPartResource),
    /// Skills explicitly attached or selected for the run.
    #[serde(alias = "command_reference")]
    SkillReference(SkillReferencePartResource),
    /// Structured user-facing failure and optional retry progress.
    Error(ErrorPartResource),
    /// Tool invocation, authorization, user-input, output, and lifecycle state.
    ToolCall(Box<ToolCallPartResource>),
    /// Plugin hook execution recorded as a first-class transcript entry.
    Hook(HookPartResource),
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
/// A plain text part of a message.
pub struct TextPartResource {
    pub text: String,
    #[serde(default, skip_serializing_if = "is_false")]
    pub synthetic: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
/// Model reasoning text attached to a message part.
pub struct ReasoningPartResource {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub summary: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub raw_content: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub encrypted_content: Option<String>,
}

impl ReasoningPartResource {
    /// Concatenates all summary segments into a single string.
    pub fn summary_text(&self) -> String {
        self.summary.concat()
    }
    /// Concatenates all raw reasoning segments into a single string.
    pub fn raw_text(&self) -> String {
        self.raw_content.concat()
    }
    /// Returns the summary text when non-empty, falling back to raw reasoning text.
    pub fn preferred_text(&self) -> String {
        let summary = self.summary_text();
        if summary.trim().is_empty() {
            self.raw_text()
        } else {
            summary
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq, Default)]
/// A message part carrying [`PartAttachment`]s.
pub struct AttachmentPartResource {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<PartAttachment>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
/// A message part that references the skills selected for the run.
pub struct SkillReferencePartResource {
    #[serde(alias = "commands")]
    pub skills: Vec<PartSkillReference>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
/// A message part representing a failure.
pub struct ErrorPartResource {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retry: Option<agena_failure::RetryProgress>,
    pub problem: agena_failure::UserProblem,
}

/// One observed plugin hook run recorded as a first-class transcript part.
/// Hook activity (for example the workflow plan's `agent.stop` autorun
/// continuation) rides the same activity pipeline as tool calls.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct HookPartResource {
    /// The hook identifier that ran, for example `agent.stop`.
    pub hook: String,
    /// The plugin that ran the hook, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub plugin_id: Option<String>,
    /// Short human-facing summary of the hook outcome.
    pub summary: String,
    /// Optional human-facing detail rendered when the activity is expanded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Optional message the hook sent to keep the run going (for example the
    /// workflow plan autorun's continuation). Carried by the hook activity.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

/// The current public read-time view of one `tool_call` part.
///
/// The durable facts are the same fields as the canonical runtime contract:
/// invocation, lifecycle, state, error, metadata, and one optional
/// [`agena_domain::RawOutput`]. Human presentation is explicitly ephemeral
/// and is kept on the part header rather than flattened into a second result
/// envelope. AI output is not represented here; it is projected from
/// `output` when needed.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolCallPartResource {
    pub call_id: i64,
    pub invocation: agena_domain::ToolInvocation,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tool_api_call: Option<agena_domain::ToolApiCall>,
    #[serde(
        default,
        skip_serializing_if = "agena_domain::OperationAuthorization::is_empty"
    )]
    pub authorization: agena_domain::OperationAuthorization,
    #[serde(
        default,
        skip_serializing_if = "agena_domain::OperationUserInput::is_empty"
    )]
    pub user_input: agena_domain::OperationUserInput,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output: Option<agena_domain::RawOutput>,
    pub resources: Vec<agena_domain::ContentRef>,
    #[serde(default)]
    pub state: agena_domain::ToolResultState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<agena_domain::OperationError>,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub metadata: std::collections::BTreeMap<String, serde_json::Value>,
    #[serde(default)]
    pub lifecycle: agena_domain::TimeRange,
}
