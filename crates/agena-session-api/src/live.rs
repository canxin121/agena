//! Live transcript snapshots, on-demand tool detail sections, and observer
//! change events.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// A separately loadable section of a tool-call detail view.
///
/// Transcript list responses load only `presentation` by default. The other
/// sections are fetched from the tool-section endpoint when the user opens
/// them, so large inputs and raw outputs do not cross the transport boundary
/// merely because their disclosure row is collapsed.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "snake_case")]
pub enum ToolDetailSection {
    /// Auxiliary tool metadata map.
    Metadata,
    /// Tool invocation arguments and raw input payload.
    Input,
    /// Full raw tool output payload.
    Output,
    /// Ephemeral human-facing presentation document.
    Presentation,
}

impl ToolDetailSection {
    /// All four tool detail sections in canonical order.
    pub const ALL: [Self; 4] = [
        Self::Metadata,
        Self::Input,
        Self::Output,
        Self::Presentation,
    ];

    /// Returns the snake_case wire name of this section.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Metadata => "metadata",
            Self::Input => "input",
            Self::Output => "output",
            Self::Presentation => "presentation",
        }
    }
}

impl std::str::FromStr for ToolDetailSection {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim() {
            "metadata" => Ok(Self::Metadata),
            "input" => Ok(Self::Input),
            "output" => Ok(Self::Output),
            "presentation" => Ok(Self::Presentation),
            other => Err(format!("unknown tool detail section: {other}")),
        }
    }
}

/// The result of fetching one tool-call section.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ToolDetailResource {
    pub part_id: i64,
    pub revision: i64,
    pub updated_at_ms: i64,
    pub section: ToolDetailSection,
    /// Output carries its lifecycle state so a cached section remains useful
    /// when only a sibling section advances the part's envelope timestamp.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part_state: Option<String>,
    pub value: Value,
}

use super::part::PartResource;

/// Return the canonical tool-call content with only the requested detail
/// sections populated. Identity, lifecycle, error, authorization, and user
/// interaction records remain available because they drive transcript state
/// and actions. Attachment references also remain available for previews; the
/// potentially large output payload stays deferred until explicitly requested.
pub fn project_tool_call_content(content: &Value, sections: &[ToolDetailSection]) -> Value {
    let Some(object) = content.as_object() else {
        return content.clone();
    };

    let has = |section| sections.contains(&section);
    let mut projected = object.clone();

    if !has(ToolDetailSection::Input) {
        projected.remove("input");
        if let Some(call_value) = projected.get_mut("tool_api_call") {
            if let Ok(mut call) =
                serde_json::from_value::<agena_domain::ToolApiCall>(call_value.clone())
            {
                // Keep only the scalar routing target so `ToolApiCall` remains valid
                // and identifiable while deferring the potentially large `input` payload.
                call.arguments.fields.retain(|field| {
                    field.name == "tool"
                        && matches!(field.value, agena_domain::StructuredValue::Text { .. })
                });
                if let Ok(serialized) = serde_json::to_value(call) {
                    *call_value = serialized;
                }
            } else if let Some(call) = call_value.as_object_mut() {
                call.remove("arguments");
            }
        }
    }

    if !has(ToolDetailSection::Metadata) {
        projected.remove("metadata");
    }

    if !has(ToolDetailSection::Output) {
        let attachment_output = object.get("output").and_then(|output| {
            let attachments = output.get("attachments")?.as_array()?;
            (!attachments.is_empty()).then(|| {
                serde_json::json!({
                    "payload": null,
                    "attachments": attachments,
                    "truncated": output.get("truncated").and_then(Value::as_bool).unwrap_or(false),
                })
            })
        });
        if let Some(output) = attachment_output {
            projected.insert("output".into(), output);
        } else {
            projected.remove("output");
        }
    }

    projected.into()
}

#[cfg(test)]
mod tool_content_projection_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn tool_arguments_follow_the_input_section() {
        let input = json!({"command": "large input".repeat(4096)});
        let full_call = agena_domain::ToolApiCall {
            function: agena_domain::ToolApiFunction::Call,
            arguments: agena_domain::StructuredObject::try_from(json!({
                "tool": "shell.exec",
                "input": input,
                "extra": "omitted",
            }))
            .unwrap(),
        };
        let expected_deferred = agena_domain::ToolApiCall {
            function: agena_domain::ToolApiFunction::Call,
            arguments: agena_domain::StructuredObject::try_from(json!({
                "tool": "shell.exec",
            }))
            .unwrap(),
        };
        let call_json = serde_json::to_value(&full_call).unwrap();
        let expected_deferred_json = serde_json::to_value(&expected_deferred).unwrap();
        let content = json!({"call_id": 1, "input": input, "tool_api_call": call_json});

        for sections in [&[][..], &[ToolDetailSection::Presentation][..]] {
            let deferred = project_tool_call_content(&content, sections);
            assert!(deferred.get("input").is_none());
            assert_eq!(deferred["tool_api_call"], expected_deferred_json);
            let parsed: agena_domain::ToolApiCall =
                serde_json::from_value(deferred["tool_api_call"].clone()).unwrap();
            assert_eq!(parsed, expected_deferred);
        }

        let loaded = project_tool_call_content(&content, &[ToolDetailSection::Input]);
        assert_eq!(loaded["input"], input);
        assert_eq!(loaded["tool_api_call"], call_json);
    }

    #[test]
    fn compact_tool_output_preserves_media_but_defers_the_payload() {
        let content = json!({
            "name": "image_generation",
            "call_id": 557,
            "output": {
                "payload": {"text": "large output".repeat(4096)},
                "attachments": [{
                    "kind": "image", "mime": "image/png", "filename": "image.png",
                    "source": {"source": "local_path", "path": "/generated/image.png"},
                    "size_bytes": 2401099,
                }],
                "truncated": false,
            },
        });
        let compact = project_tool_call_content(&content, &[ToolDetailSection::Presentation]);
        assert_eq!(
            compact["output"]["attachments"],
            content["output"]["attachments"]
        );
        assert!(compact["output"]["payload"].is_null());
        assert!(compact.to_string().len() < 1024);
        let output: agena_domain::RawOutput =
            serde_json::from_value(compact["output"].clone()).unwrap();
        assert!(output.payload.is_none());
        assert_eq!(output.attachments.len(), 1);

        let complete = project_tool_call_content(&content, &[ToolDetailSection::Output]);
        assert_eq!(complete["output"], content["output"]);
    }

    #[test]
    fn compact_tool_output_without_attachments_stays_omitted() {
        for output in [json!({"payload": "text"}), json!({"attachments": []})] {
            let content = json!({"call_id": 1, "output": output});
            let compact = project_tool_call_content(&content, &[ToolDetailSection::Presentation]);
            assert!(compact.get("output").is_none());
            assert_eq!(compact["call_id"], 1);
            assert!(content.get("output").is_some());
        }
    }
}

/// Factual membership and paging metadata for one run's child window.
/// Clients decide how to display, combine or fold these children.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RunSummaryResource {
    pub run_id: i64,
    pub part_count: u64,
    pub page: super::pagination::PageInfo,
}

/// Current ordered part snapshot used for initial load and reconnect catch-up.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct SessionPartsResource {
    pub session_id: i64,
    /// Session metadata/configuration version. Execution and content changes
    /// can keep this value unchanged; it is not a transcript replay cursor.
    pub version: i64,
    pub parts: Vec<PartResource>,
    pub runs: Vec<RunSummaryResource>,
    /// Exact count of user-send messages in the session. Raw part snapshots
    /// may omit it; transcript pages populate it so clients can display the
    /// full history size without loading every page first.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub user_message_count: Option<u64>,
    /// Cursor metadata for newest-first keyset pagination. `parts` itself is
    /// returned chronologically so renderers can append it directly.
    pub page: super::pagination::PageInfo,
}

/// Lightweight navigation entry for one user or assistant message boundary.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct MessageIndexEntryResource {
    /// 1-based user message ordinal for user turns; omitted on non-user runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ordinal: Option<u64>,
    /// Owning user message ID (equals `anchor_part_id` on user turns).
    pub message_id: i64,
    /// Anchor part ID that starts this message or run.
    pub anchor_part_id: i64,
    /// Run ID used with `/runs` and `/parts?run_ids=...`.
    pub run_id: i64,
    /// `"user"` for user turns, `"assistant"` for model/system runs.
    pub role: String,
}

/// Lightweight ordered navigation index of all visible message boundaries in a session.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SessionMessageIndexResource {
    pub session_id: i64,
    pub version: i64,
    pub user_message_count: u64,
    pub entries: Vec<MessageIndexEntryResource>,
}

/// A committed Part or session mutation. This observer
/// notification is never persisted, replayed, or assigned a global sequence.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SessionChangeResource {
    /// A new transcript part was committed to the session.
    PartAdded {
        session_id: i64,
        part: Box<PartResource>,
    },
    /// An existing transcript part was updated in place.
    PartUpdated {
        session_id: i64,
        part: Box<PartResource>,
    },
    /// A transcript part was removed (for example during a rewind).
    PartRemoved {
        session_id: i64,
        part_id: i64,
    },
    /// Session metadata (title, favorite, pin, version) was updated.
    SessionMetaUpdated {
        session_id: i64,
        version: i64,
        title: String,
        favorite: bool,
        pinned: bool,
        updated_at_ms: i64,
    },
    /// The session was deleted.
    SessionDeleted {
        session_id: i64,
        workspace_id: Option<i64>,
    },
}

impl SessionChangeResource {
    /// Returns the session ID affected by this change event.
    pub fn session_id(&self) -> i64 {
        match self {
            Self::PartAdded { session_id, .. }
            | Self::PartUpdated { session_id, .. }
            | Self::PartRemoved { session_id, .. }
            | Self::SessionDeleted { session_id, .. }
            | Self::SessionMetaUpdated { session_id, .. } => *session_id,
        }
    }
}

#[cfg(test)]
mod session_change_tests {
    use super::*;

    #[test]
    fn deleted_session_preserves_nullable_workspace_identity() {
        for workspace_id in [None, Some(42)] {
            let change = SessionChangeResource::SessionDeleted {
                session_id: 7,
                workspace_id,
            };
            let value = serde_json::to_value(&change).unwrap();
            assert_eq!(value["workspace_id"], serde_json::json!(workspace_id));
            assert_eq!(
                serde_json::from_value::<SessionChangeResource>(value).unwrap(),
                change
            );
        }
    }
}

/// Ephemeral, non-session runtime signal. `kind` is open-ended; `payload`
/// contains the signal-specific current value.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct RuntimeSignalResource {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<i64>,
    pub payload: Value,
}
