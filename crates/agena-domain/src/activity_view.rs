//! Activity rendering and model/human projection domain core.
//!
//! Three core primitives define activity presentation:
//! - [`RawOutput`]: Single source of truth persisted for an activity (payload, fields,
//!   attachments, and managed outputs). Model and human views are projected on demand
//!   and never persisted separately.
//! - [`ViewBlock`]: Unified rendering contract shared across tool renderers, streaming
//!   deltas, TUI, and Web clients.
//! - [`RenderDelta`] / [`DeltaMode`]: Incremental streaming updates pushed to clients
//!   while an operation is running.
//!
//! Views are pure projections (`for_model` / `render_human`), never duplicated copies;
//! rendering lives with each tool while the runtime handles scheduling and fallbacks.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::{ArtifactRef, CommandOutputStream, FileChangeRecord, WebSearchResult};

/// Update mode for a streaming [`RenderDelta`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[derive(Default)]
pub enum DeltaMode {
    /// Insert a new view block.
    #[default]
    New,
    /// Append to an existing block with the same `block_id` (e.g., log or Markdown streaming).
    Append,
    /// Replace an existing block with the same `block_id` in full.
    Replace,
}

/// Declarative view block shared by tool `render_human` output and streaming `RenderDelta`s.
///
/// `id` is the stable merge key used by clients: `Append` and `Replace` deltas with the
/// same `id` update that block in place, while a new `id` (or `None`) inserts a new block.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ViewBlock {
    Text {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        text: String,
    },
    Markdown {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        text: String,
    },
    Json {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        value: serde_json::Value,
    },
    Table {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        columns: Vec<String>,
        rows: Vec<Vec<serde_json::Value>>,
    },
    Log {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        stream: CommandOutputStream,
        text: String,
    },
    Command {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        command: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        exit_code: Option<i32>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        stdout: String,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        stderr: String,
    },
    FileChanges {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        changes: Vec<FileChangeRecord>,
    },
    Diff {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        diff: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        language: Option<String>,
    },
    SearchResults {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        items: Vec<WebSearchResult>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total: Option<u64>,
    },
    Media {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        artifact: ArtifactRef,
    },
    Content {
        id: String,
        resource: crate::ContentRef,
        #[serde(default)]
        format: crate::ContentFormat,
    },
    ShellProcess {
        id: String,
        process_id: String,
    },
    /// Retained for reading historical view documents.
    MonitorSubscription {
        id: String,
        subscription_id: String,
    },
    AgentSession {
        id: String,
        session_id: i64,
    },
    BrowserPage {
        id: String,
        page_id: String,
    },
    Progress {
        id: String,
        phase: String,
        completed: u64,
        total: Option<u64>,
        unit: Option<String>,
    },
    Custom {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
        kind: String,
        #[serde(default, skip_serializing_if = "serde_json::Value::is_null")]
        schema: serde_json::Value,
        #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
        presentation: BTreeMap<String, String>,
    },
}

impl ViewBlock {
    /// Returns the stable block identifier used as the client merge key, if present.
    pub fn block_id(&self) -> Option<&str> {
        match self {
            Self::Text { id, .. }
            | Self::Markdown { id, .. }
            | Self::Json { id, .. }
            | Self::Table { id, .. }
            | Self::Log { id, .. }
            | Self::Command { id, .. }
            | Self::FileChanges { id, .. }
            | Self::Diff { id, .. }
            | Self::SearchResults { id, .. }
            | Self::Media { id, .. }
            | Self::Custom { id, .. } => id.as_deref(),
            Self::Content { id, .. }
            | Self::ShellProcess { id, .. }
            | Self::MonitorSubscription { id, .. }
            | Self::AgentSession { id, .. }
            | Self::BrowserPage { id, .. }
            | Self::Progress { id, .. } => Some(id),
        }
    }

    /// Replace a projection's merge key while preserving the block contents.
    pub fn set_block_id(&mut self, new_id: String) {
        match self {
            Self::Text { id, .. }
            | Self::Markdown { id, .. }
            | Self::Json { id, .. }
            | Self::Table { id, .. }
            | Self::Log { id, .. }
            | Self::Command { id, .. }
            | Self::FileChanges { id, .. }
            | Self::Diff { id, .. }
            | Self::SearchResults { id, .. }
            | Self::Media { id, .. }
            | Self::Custom { id, .. } => *id = Some(new_id),
            Self::Content { id, .. }
            | Self::ShellProcess { id, .. }
            | Self::MonitorSubscription { id, .. }
            | Self::AgentSession { id, .. }
            | Self::BrowserPage { id, .. }
            | Self::Progress { id, .. } => *id = new_id,
        }
    }

    /// Returns the plain text payload for `Text`, `Markdown`, `Log`, and `Diff` blocks.
    pub fn text_value(&self) -> Option<&str> {
        match self {
            Self::Text { text, .. }
            | Self::Markdown { text, .. }
            | Self::Log { text, .. }
            | Self::Diff { diff: text, .. } => Some(text.as_str()),
            _ => None,
        }
    }

    /// Constructs a `ViewBlock::Log` with an explicit block `id`.
    pub fn log(
        id: impl Into<String>,
        stream: CommandOutputStream,
        text: impl Into<String>,
    ) -> Self {
        Self::Log {
            id: Some(id.into()),
            stream,
            text: text.into(),
        }
    }
}

/// Incremental live-rendering update pushed to human-facing clients during streaming.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RenderDelta {
    /// Stable target block identifier; `None` inserts a new block.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub block_id: Option<String>,
    #[serde(default)]
    pub mode: DeltaMode,
    pub view: ViewBlock,
}

impl RenderDelta {
    /// Creates a `DeltaMode::New` delta for `view`.
    pub fn new(view: ViewBlock) -> Self {
        Self {
            block_id: view.block_id().map(ToOwned::to_owned),
            mode: DeltaMode::New,
            view,
        }
    }

    /// Creates a `DeltaMode::Append` delta targeting `block_id`.
    pub fn append(block_id: impl Into<String>, view: ViewBlock) -> Self {
        Self {
            block_id: Some(block_id.into()),
            mode: DeltaMode::Append,
            view,
        }
    }

    /// Creates a `DeltaMode::Replace` delta targeting `block_id`.
    pub fn replace(block_id: impl Into<String>, view: ViewBlock) -> Self {
        Self {
            block_id: Some(block_id.into()),
            mode: DeltaMode::Replace,
            view,
        }
    }
}

/// Single source of truth persisted for an activity's output.
///
/// - `payload`: Tool-defined raw result (text, exit codes, pagination, structured fields).
/// - `attachments` / `managed_outputs`: Associated result resources.
///
/// Both model projections and human renderings are derived on demand from this record.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RawOutput {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub payload: Option<serde_json::Value>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fields: Vec<crate::ContentField>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attachments: Vec<crate::AttachmentItem>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub managed_outputs: Vec<crate::ToolManagedOutput>,
    #[serde(default)]
    pub truncated: bool,
}

impl RawOutput {
    /// Constructs a `RawOutput` wrapping plain text in a `{"text": ...}` payload.
    pub fn text(text: impl Into<String>) -> Self {
        let text = text.into();
        Self {
            payload: (!text.is_empty()).then(|| serde_json::json!({"text": text})),
            ..Self::default()
        }
    }

    /// Extracts the plain text string from `payload` if it is a JSON string or contains a `"text"` string field.
    pub fn text_content(&self) -> &str {
        self.payload
            .as_ref()
            .and_then(|payload| {
                payload
                    .as_str()
                    .or_else(|| payload.get("text").and_then(serde_json::Value::as_str))
            })
            .unwrap_or_default()
    }

    /// Returns `true` when no payload, resources, or truncation flag are set.
    pub fn is_empty(&self) -> bool {
        self.payload.is_none() && !self.has_resources() && !self.truncated
    }

    /// Includes values spilled out of the inline payload into content resources.
    pub fn has_resources(&self) -> bool {
        !self.fields.is_empty() || !self.attachments.is_empty() || !self.managed_outputs.is_empty()
    }

    /// A structured tool result is authoritative; formatted previews are not
    /// another durable result. Text-only tools keep their text in the payload.
    pub fn from_parts(
        payload: Option<serde_json::Value>,
        text: impl Into<String>,
        attachments: Vec<crate::AttachmentItem>,
        managed_outputs: Vec<crate::ToolManagedOutput>,
        truncated: bool,
    ) -> Self {
        let payload = payload.or_else(|| Self::text(text).payload);
        Self {
            payload,
            fields: Vec::new(),
            attachments,
            managed_outputs,
            truncated,
        }
    }
}

/// Read-only view interface exposing persisted labels and raw output of an activity.
///
/// Implementors return only already-persisted metadata and `RawOutput`; human and model
/// views are generated separately by projectors and renderers.
pub trait ActivityView {
    /// Returns the persisted activity title.
    fn title(&self) -> &str;
    /// Returns the persisted activity summary.
    fn summary(&self) -> &str;
    /// Returns the persisted `RawOutput`, if this activity carries output data.
    fn raw_output(&self) -> Option<&RawOutput>;
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
/// Human presentation of one part's durable facts. It is kind-agnostic:
/// every part kind may carry one, and clients read it through the part-level
/// `presentation` field instead of probing `content`.
pub struct PartDocument {
    pub title: String,
    pub summary: String,
    pub blocks: Vec<ViewBlock>,
}
