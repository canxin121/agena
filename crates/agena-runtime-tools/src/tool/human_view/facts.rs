use agena_domain::RawOutput;
use agena_tool::{ToolResultData, normalize_tool_summary};
use serde_json::{Map, Value};

use super::BuiltinHumanRenderer;

impl BuiltinHumanRenderer {
    /// Derive a compact summary from the redaction-safe result facts.
    pub fn human_summary(raw: &RawOutput) -> String {
        Self::summary_with_data(&ToolResultData::new(raw), None)
    }

    /// Share typed facts with the collapsed title. Descriptive summaries fill
    /// in results that carry only a generic completion marker.
    pub fn human_summary_for_tool(tool_name: &str, raw: &RawOutput) -> String {
        Self::summary_with_data(&ToolResultData::new(raw), Some(tool_name))
    }

    fn summary_with_data(data: &ToolResultData<'_>, tool_name: Option<&str>) -> String {
        if let Some(fragment) = data.specific_fragment(tool_name.unwrap_or_default())
            && fragment != "completed"
        {
            return normalize_tool_summary(fragment);
        }
        if let Some(summary) = data.result_object().and_then(|object| {
            ["summary", "message", "title", "description"]
                .into_iter()
                .find_map(|key| {
                    object
                        .get(key)
                        .and_then(Value::as_str)
                        .and_then(agena_tool::compact_result_text)
                })
        }) {
            return summary;
        }
        let fragment = data.generic_result_fragment();
        if fragment.is_empty() {
            if data.text_json().is_some()
                || data
                    .result_object()
                    .is_some_and(|object| object.keys().any(|key| key != "text"))
            {
                return "Result available".to_owned();
            }
            return "No output".to_owned();
        }
        normalize_tool_summary(fragment)
    }

    pub(super) fn object_text(object: &Map<String, Value>, key: &str) -> String {
        object
            .get(key)
            .filter(|value| !value.is_null())
            .map(Self::generic_field_value)
            .unwrap_or_default()
    }

    pub(super) fn object_string(object: &Map<String, Value>, key: &str) -> Option<String> {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(ToOwned::to_owned)
    }

    pub(super) fn object_count(object: &Map<String, Value>, key: &str) -> usize {
        object
            .get(key)
            .and_then(Value::as_u64)
            .and_then(|count| usize::try_from(count).ok())
            .unwrap_or_default()
    }

    pub(super) fn object_array<'a>(
        object: &'a Map<String, Value>,
        key: &str,
    ) -> Option<&'a Vec<Value>> {
        object.get(key).and_then(Value::as_array)
    }
}
