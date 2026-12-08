use std::collections::BTreeMap;

use crate::part::AttachmentItem;
use agena_domain::mcp_connections::{APP_METADATA_KEY, APP_RESULT_METADATA_KEY};
use agena_domain::{RawOutput, ToolManagedOutput, ToolOutput};
use serde_json::Value;

use super::ToolPayloadOutput;
use agena_tool::ApplyPatchExecution;

#[derive(Debug, Clone, PartialEq, Eq, Default)]
/// View of a tool execution result.
pub struct ToolExecutionView {
    pub title: String,
    pub summary: String,
    pub output_text: String,
    pub metadata: BTreeMap<String, String>,
    pub attachments: Vec<AttachmentItem>,
}

impl ToolExecutionView {
    /// Constructs a simple `ToolExecutionView` with a title, summary, and neutral output text.
    pub fn simple(
        title: impl Into<String>,
        summary: impl Into<String>,
        output_text: impl Into<String>,
    ) -> Self {
        Self {
            title: agena_tool::normalize_tool_title(title.into()),
            summary: agena_tool::normalize_tool_summary(summary.into()),
            output_text: output_text.into(),
            metadata: BTreeMap::new(),
            attachments: Vec::new(),
        }
    }

    /// Project the core presentation view into the runtime-neutral tool
    /// execution contract. Runtime-private attachments intentionally stay on this type.
    pub fn summary(&self) -> agena_tool::ToolExecutionSummary {
        self.summary_with_payload(None)
    }

    fn summary_with_payload(&self, payload: Option<Value>) -> agena_tool::ToolExecutionSummary {
        agena_tool::ToolExecutionSummary {
            title: self.title.clone(),
            summary: self.summary.clone(),
            output_text: if payload
                .as_ref()
                .is_some_and(|value| is_serialized_json(&self.output_text, value))
            {
                String::new()
            } else {
                self.output_text.clone()
            },
            payload,
            metadata: self
                .public_metadata()
                .map(|(key, value)| (key.clone(), value.clone()))
                .collect(),
            attachments: self
                .attachments
                .iter()
                .map(|attachment| agena_tool::ToolAttachmentSummary {
                    kind: attachment.kind.as_ref().to_owned(),
                    mime: attachment.mime.clone(),
                    label: attachment.summary_label(),
                    size_bytes: attachment.size_bytes,
                    source_hint: attachment.source.summary_hint().map(ToOwned::to_owned),
                })
                .collect(),
        }
    }

    fn public_metadata(&self) -> impl Iterator<Item = (&String, &String)> {
        self.metadata
            .iter()
            .filter(|(key, _)| !matches!(key.as_str(), APP_METADATA_KEY | APP_RESULT_METADATA_KEY))
    }

    /// Builds a `RawOutput` combining the serialized `output` payload with this view's attachments and metadata.
    pub fn raw_output(&self, output: &ToolOutput) -> RawOutput {
        self.raw_output_with_payload(
            output.to_json_payload(),
            self.attachments.clone(),
            output.managed_outputs.clone(),
            output.truncated,
        )
    }

    /// Move the execution payload and attachments into their durable representation.
    pub fn take_raw_output(&mut self, mut output: ToolOutput) -> RawOutput {
        let attachments = std::mem::take(&mut self.attachments);
        let managed_outputs = std::mem::take(&mut output.managed_outputs);
        let truncated = output.truncated;
        self.raw_output_with_payload(
            output.into_json_payload(),
            attachments,
            managed_outputs,
            truncated,
        )
    }

    fn raw_output_with_payload(
        &self,
        payload: Option<Value>,
        attachments: Vec<AttachmentItem>,
        managed_outputs: Vec<ToolManagedOutput>,
        truncated: bool,
    ) -> RawOutput {
        let mut object = match payload {
            Some(Value::Object(fields)) => fields,
            Some(value) => {
                return RawOutput::from_parts(
                    Some(value),
                    "",
                    attachments,
                    managed_outputs,
                    truncated,
                );
            }
            None if self.output_text.is_empty() => serde_json::Map::new(),
            None => serde_json::Map::from_iter([(
                "text".into(),
                Value::String(self.output_text.clone()),
            )]),
        };
        if let Some(report) = self.metadata.get(super::POST_EDIT_VALIDATION)
            && let Ok(report) = serde_json::from_str(report)
        {
            object
                .entry(super::POST_EDIT_VALIDATION.to_owned())
                .or_insert(report);
        }
        // Typed execution facts and tool-owned metadata are authoritative.
        let additional = self
            .public_metadata()
            .filter(|(key, _)| {
                !matches!(key.as_str(), super::POST_EDIT_VALIDATION | "metadata")
                    && !object.contains_key(*key)
                    && object
                        .get("read_info")
                        .and_then(|info| info.get(*key))
                        .is_none()
                    && object
                        .get("metadata")
                        .and_then(|metadata| metadata.get(*key))
                        .is_none()
            })
            .map(|(key, value)| (key.clone(), Value::String(value.clone())))
            .collect::<Vec<_>>();
        if !additional.is_empty()
            && let Value::Object(metadata) = object
                .entry("metadata".to_owned())
                .or_insert_with(|| Value::Object(Default::default()))
        {
            metadata.extend(additional);
        }
        RawOutput::from_parts(
            (!object.is_empty()).then_some(Value::Object(object)),
            "",
            attachments,
            managed_outputs,
            truncated,
        )
    }

    /// Apply presentation fields returned by a runtime/plugin boundary.
    /// Concrete attachments remain owned by the core execution view.
    pub fn apply_neutral_fields(
        &mut self,
        title: String,
        summary: String,
        output_text: String,
        metadata: impl IntoIterator<Item = (String, String)>,
    ) {
        self.title = agena_tool::normalize_tool_title(title);
        self.summary = agena_tool::normalize_tool_summary(summary);
        self.output_text = output_text;
        self.metadata.extend(metadata);
    }

    /// Replaces the neutral plain-text output string stored on this view.
    pub fn set_neutral_output(&mut self, output_text: String) {
        self.output_text = output_text;
    }

    /// Sets and normalizes the human-facing title of this tool execution view.
    pub fn set_title(&mut self, title: impl Into<String>) {
        self.title = agena_tool::normalize_tool_title(title.into());
    }

    /// Normalizes both title and summary text according to Agena's presentation rules.
    pub fn normalize_presentation(&mut self) {
        self.title = agena_tool::normalize_tool_title(&self.title);
        self.summary = agena_tool::normalize_tool_summary(&self.summary);
    }

    /// Inserts a neutral string metadata entry onto this view.
    pub fn insert_neutral_metadata(&mut self, key: impl Into<String>, value: impl Into<String>) {
        self.metadata.insert(key.into(), value.into());
    }
}

fn is_serialized_json(text: &str, value: &Value) -> bool {
    struct MatchBytes<'a>(&'a [u8]);
    impl std::io::Write for MatchBytes<'_> {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 = self
                .0
                .strip_prefix(bytes)
                .ok_or(std::io::ErrorKind::InvalidData)?;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut matched = MatchBytes(text.as_bytes());
    serde_json::to_writer(&mut matched, value).is_ok() && matched.0.is_empty()
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Result of a payload-based tool execution.
pub struct ToolPayloadExecution {
    pub output: ToolPayloadOutput,
    pub view: ToolExecutionView,
    pub apply_patch: Option<ApplyPatchExecution>,
}

impl ToolPayloadExecution {
    /// Pairs a typed `ToolPayloadOutput` with its human-facing `ToolExecutionView`.
    pub fn new(output: ToolPayloadOutput, view: ToolExecutionView) -> Self {
        Self {
            output,
            view,
            apply_patch: None,
        }
    }

    /// Project the executor result into the runtime-neutral summary contract.
    pub fn summary(&self) -> agena_tool::ToolExecutionSummary {
        self.view.summary_with_payload(self.output.json_payload())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
/// Result of a tool invocation execution.
pub struct ToolInvocationExecution {
    pub output: ToolOutput,
    pub view: ToolExecutionView,
    pub apply_patch: Option<ApplyPatchExecution>,
}

impl ToolInvocationExecution {
    /// Pairs a resolved `ToolOutput` with its human-facing `ToolExecutionView`.
    pub fn new(output: ToolOutput, view: ToolExecutionView) -> Self {
        Self {
            output,
            view,
            apply_patch: None,
        }
    }
}

impl From<ToolPayloadExecution> for ToolInvocationExecution {
    fn from(value: ToolPayloadExecution) -> Self {
        let output = value.output.into_tool_output();
        Self {
            output,
            view: value.view,
            apply_patch: value.apply_patch,
        }
    }
}

impl ToolInvocationExecution {
    /// Project the executor result into the runtime-neutral summary contract.
    pub fn summary(&self) -> agena_tool::ToolExecutionSummary {
        self.view
            .summary_with_payload(self.output.to_json_payload())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn raw_output_does_not_duplicate_output_text_into_structured_payloads() {
        let view = ToolExecutionView::simple("Fetch", "Completed", "Human summary");
        let structured = json!({"results": [{"url": "https://example.test", "body": "content"}]});
        let output = ToolOutput::from_json_payload(Some(&structured)).unwrap();
        let raw = view.raw_output(&output);
        assert_eq!(raw.payload, Some(structured));

        let empty = ToolOutput::default();
        let plain = view.raw_output(&empty);
        assert_eq!(plain.text_content(), "Human summary");
    }

    #[test]
    fn raw_output_preserves_array_and_scalar_payloads() {
        let mut view = ToolExecutionView::simple("Fetch", "Completed", "fallback text");
        view.metadata.insert("presentation".into(), "label".into());
        for payload in [
            json!([{"id":7}]),
            json!(false),
            json!(42),
            json!("value"),
            Value::Null,
        ] {
            let output = ToolOutput::from_json_payload(Some(&payload)).unwrap();
            assert_eq!(view.raw_output(&output).payload.as_ref(), Some(&payload));
            assert_eq!(view.take_raw_output(output).payload, Some(payload));
        }
    }

    #[test]
    fn typed_read_facts_and_serialized_payload_are_reported_once() {
        let payload = json!({"read_info":{"next_offset":10,"truncated":false},"text":"content"});
        let output = ToolOutput::from_json_payload(Some(&payload)).unwrap();
        let mut view = ToolExecutionView::simple("Read", "Completed", payload.to_string());
        view.metadata.extend([
            ("next_offset".into(), "10".into()),
            ("truncated".into(), "false".into()),
            ("display_hint".into(), "read".into()),
        ]);
        let raw = view.raw_output(&output);
        assert_eq!(
            raw.payload,
            Some(json!({
                "read_info": {"next_offset":10,"truncated":false},
                "text":"content", "metadata":{"display_hint":"read"}
            }))
        );
        let summary = ToolInvocationExecution::new(output, view).summary();
        assert_eq!(summary.payload, Some(payload));
        assert!(summary.output_text.is_empty());
    }
}
