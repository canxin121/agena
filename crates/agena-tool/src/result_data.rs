use std::cell::OnceCell;

use agena_domain::RawOutput;
use serde_json::{Map, Value};

use crate::invocation_title::{compact_result_text, format_count, normalized_tool_identity};
use crate::provider_tools;
use crate::result_fragments::{
    exit_code_fragment, is_local_shell_identity, is_provider_tool_identity,
    result_title_fragment_from_object, tool_result_fragment, tool_result_fragment_from_text,
};

/// Borrow the durable payload and decode a legacy JSON text result once for a
/// human projection. Structured payloads own their facts when both are present.
pub struct ToolResultData<'a> {
    raw: &'a RawOutput,
    text_json: OnceCell<Option<Value>>,
    json_text: bool,
}

impl<'a> ToolResultData<'a> {
    pub fn new(raw: &'a RawOutput) -> Self {
        Self {
            raw,
            text_json: OnceCell::new(),
            json_text: is_result_json_text(raw.text_content()),
        }
    }

    pub fn source_text(&self) -> &'a str {
        self.raw.text_content()
    }

    pub fn text_json(&self) -> Option<&Value> {
        if !self.json_text {
            return None;
        }
        self.text_json
            .get_or_init(|| parse_result_json(self.source_text()))
            .as_ref()
    }

    pub fn plain_text(&self) -> &'a str {
        if self.json_text {
            ""
        } else {
            self.raw.text_content()
        }
    }

    pub fn payload_object(&self) -> Option<&'a Map<String, Value>> {
        self.raw.payload.as_ref().and_then(Value::as_object)
    }

    /// Prefer meaningful structured fields over a text wrapper. A legacy
    /// payload with only a JSON text channel uses the decoded object directly.
    pub fn result_object(&self) -> Option<&Map<String, Value>> {
        self.payload_object()
            .filter(|object| object.keys().any(|key| key != "text"))
            .or_else(|| self.text_json().and_then(Value::as_object))
            .or_else(|| self.payload_object())
    }

    pub fn specific_fragment(&self, tool_name: &str) -> Option<String> {
        self.specific_fragment_for_identity(&normalized_tool_identity(tool_name), None)
            .map(|fragment| self.finalize(fragment))
    }

    fn specific_fragment_for_identity(&self, key: &str, command: Option<&str>) -> Option<String> {
        let object = self.result_object();
        if let Some(failure) = object.and_then(terminal_failure) {
            if failure == "failed"
                && (is_local_shell_identity(key) || key == "chatgpt.shell")
                && let Some(exit) = object
                    .and_then(|object| object.get("exit_code"))
                    .and_then(value_as_i64)
                && exit != 0
            {
                return Some(format!("failed · exit {exit}"));
            }
            return Some(failure.to_owned());
        }
        if is_provider_tool_identity(key)
            && let Some(failure) = object.and_then(provider_tools::receipt_failure)
        {
            return Some(failure.to_owned());
        }
        if (key == "image_generation" || (is_provider_tool_identity(key) && key.contains("image")))
            && !self.raw.attachments.is_empty()
        {
            return Some(format_count(self.raw.attachments.len(), "images"));
        }
        if let Some(fragment) = object.and_then(|object| tool_result_fragment(key, object, command))
        {
            return Some(fragment);
        }
        if let Some(code) = object
            .and_then(|object| object.get("exit_code"))
            .and_then(value_as_i64)
        {
            return Some(exit_code_fragment(code));
        }
        if let Some(fragment) = tool_result_fragment_from_text(key, self.plain_text()) {
            return Some(fragment);
        }
        (is_provider_tool_identity(key) && !self.raw.text_content().trim().is_empty())
            .then(|| "response received".to_owned())
    }

    pub(crate) fn result_fragment_for_identity(&self, key: &str, command: Option<&str>) -> String {
        self.specific_fragment_for_identity(key, command)
            .map_or_else(
                || self.generic_result_fragment(),
                |fragment| self.finalize(fragment),
            )
    }

    pub fn generic_result_fragment(&self) -> String {
        let fragment = self
            .result_object()
            .and_then(result_title_fragment_from_object)
            .or_else(|| compact_result_text(self.plain_text()))
            .unwrap_or_default();
        self.finalize(fragment)
    }

    fn finalize(&self, mut fragment: String) -> String {
        let truncated = self.raw.truncated
            || self.result_object().is_some_and(|object| {
                object.get("truncated").and_then(Value::as_bool) == Some(true)
            });
        if fragment.is_empty()
            || matches!(
                fragment.as_str(),
                "completed" | "response received" | "image response received"
            )
        {
            if !self.raw.attachments.is_empty() {
                fragment = format_count(self.raw.attachments.len(), "attachments");
            } else if !self.raw.managed_outputs.is_empty() {
                fragment = format_count(self.raw.managed_outputs.len(), "outputs saved");
            } else if !self.raw.fields.is_empty() && fragment.is_empty() {
                fragment = format_count(self.raw.fields.len(), "output fields");
            }
        }
        if truncated {
            if fragment.is_empty() {
                return "output truncated".to_owned();
            }
            if !fragment.split(" · ").any(|part| part == "truncated") {
                fragment.push_str(" · truncated");
            }
        }
        fragment
    }
}

/// A JSON-shaped result should never become an unfiltered text preview. This
/// also recognizes clipped objects and arrays, where decoding can fail.
pub fn is_result_json_text(text: &str) -> bool {
    let text = json_fence_body(text.trim());
    text.starts_with('{')
        || text.strip_prefix('[').is_some_and(|tail| {
            tail.trim_start().starts_with([
                '"', '{', '[', ']', '-', '0', '1', '2', '3', '4', '5', '6', '7', '8', '9',
            ]) || ["true", "false", "null"]
                .iter()
                .any(|value| tail.trim_start().starts_with(value))
        })
        || (text.starts_with('"') && text.contains(r#"\""#) && text.contains('{'))
}

pub fn parse_result_json(text: &str) -> Option<Value> {
    let value = serde_json::from_str(json_fence_body(text.trim())).ok()?;
    if let Value::String(text) = &value
        && is_result_json_text(text)
    {
        return serde_json::from_str(json_fence_body(text.trim())).ok();
    }
    Some(value)
}

/// Position of an object embedded in an otherwise plain result message.
pub fn embedded_result_json_offset(text: &str) -> Option<usize> {
    text.match_indices('{').find_map(|(offset, _)| {
        let contents = text[offset + 1..].trim_start();
        (contents.starts_with('"') || contents.starts_with(r#"\""#)).then_some(offset)
    })
}

fn json_fence_body(text: &str) -> &str {
    let Some((start, rest)) = text.split_once('\n') else {
        return text;
    };
    if matches!(start.trim_end(), "```json" | "```" | "~~~json" | "~~~") {
        return rest.trim_end_matches("```").trim_end_matches("~~~").trim();
    }
    text
}

pub(crate) fn terminal_failure(object: &Map<String, Value>) -> Option<&'static str> {
    for key in ["status", "state", "outcome"] {
        if let Some(status) = object.get(key).and_then(Value::as_str).map(str::trim) {
            let failure = match status.to_ascii_lowercase().as_str() {
                "error" | "failed" | "failure" | "exception" => "failed",
                "cancelled" | "canceled" => "cancelled",
                "timed_out" | "timeout" | "timed out" => "timed out",
                "permission_denied" | "permission denied" => "permission denied",
                "declined" => "declined",
                "outcome_unknown" | "outcome unknown" | "unconfirmed_hosted_execution" => {
                    "outcome unknown"
                }
                "blocked_client_execution" => "blocked",
                _ => continue,
            };
            return Some(failure);
        }
    }
    if object.get("timed_out").and_then(Value::as_bool) == Some(true) {
        return Some("timed out");
    }
    (["is_error", "isError"]
        .iter()
        .any(|key| object.get(*key).and_then(Value::as_bool) == Some(true))
        || ["ok", "success"]
            .iter()
            .any(|key| object.get(*key).and_then(Value::as_bool) == Some(false))
        || ["error", "errors"]
            .iter()
            .any(|key| object.get(*key).is_some_and(has_error_value)))
    .then_some("failed")
}

pub(crate) fn has_error_value(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(false) => false,
        Value::String(error) => !error.trim().is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
        _ => true,
    }
}

/// Stable result facts for file discovery and text search. Headline and detail
/// renderers share counts and completeness; row layout and output limits stay
/// with each renderer. This reads only documented result fields and never
/// copies file content into a summary.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileSearchResultFacts {
    pub count: Option<u64>,
    pub truncated: bool,
    pub scan_complete: Option<bool>,
    matching_files: bool,
}

impl FileSearchResultFacts {
    pub fn glob(object: &serde_json::Map<String, serde_json::Value>) -> Self {
        Self {
            count: object.get("count").and_then(value_as_u64).or_else(|| {
                object
                    .get("paths")
                    .and_then(serde_json::Value::as_array)
                    .map(|paths| paths.len() as u64)
            }),
            truncated: object.get("truncated").and_then(serde_json::Value::as_bool) == Some(true),
            ..Self::default()
        }
    }

    pub fn grep(object: &serde_json::Map<String, serde_json::Value>) -> Self {
        let mode = match object.get("mode") {
            None => "content",
            Some(value) => value.as_str().unwrap_or(""),
        };
        let scan_complete = object
            .get("scan_complete")
            .and_then(serde_json::Value::as_bool);
        let records = object.get("records").and_then(serde_json::Value::as_array);
        let legacy_results = object.get("results").and_then(serde_json::Value::as_array);
        let count = object.get("matches").and_then(value_as_u64).or_else(|| {
            if let Some(records) = records.filter(|records| !records.is_empty()) {
                // Context lines are not matches. Files/count modes report
                // matching files; a Count record's count is a per-file line
                // count (possibly partial), not the number of result files.
                // Unknown future record kinds must not become a false zero.
                return records.iter().try_fold(0_u64, |count, record| {
                    let kind = record.get("kind")?.as_str()?;
                    let matched = match (mode, kind) {
                        ("content", "line") => record.get("matched")?.as_bool()?,
                        ("files", "file") | ("count", "count") => true,
                        _ => return None,
                    };
                    Some(count + u64::from(matched))
                });
            }
            // Empty arrays are omitted by the current typed payload. An
            // explicit scan marker still establishes an empty searched
            // portion, while an opaque/missing result remains unknown.
            legacy_results
                .map(|results| results.len() as u64)
                .or_else(|| {
                    (matches!(mode, "content" | "files" | "count")
                        && object
                            .get("records")
                            .is_none_or(serde_json::Value::is_array)
                        && object
                            .get("results")
                            .is_none_or(serde_json::Value::is_array)
                        && (records.is_some() || scan_complete.is_some()))
                    .then_some(0)
                })
        });
        Self {
            count,
            truncated: object.get("truncated").and_then(serde_json::Value::as_bool) == Some(true),
            scan_complete,
            matching_files: matches!(mode, "files" | "count"),
        }
    }

    pub fn count_text(&self) -> Option<String> {
        let count = self.count?;
        let label = match (self.matching_files, count) {
            (true, 1) => "matching file",
            (true, _) => "matching files",
            (false, 1) => "match",
            (false, _) => "matches",
        };
        Some(format!("{count} {label}"))
    }

    pub fn result_fragment(&self) -> Option<String> {
        let mut fragment = self.count_text()?;
        if self.truncated {
            fragment.push_str(" · truncated");
        } else if self.scan_complete == Some(false) {
            fragment.push_str(" · incomplete");
        }
        Some(fragment)
    }
}

pub(crate) fn value_as_i64(value: &serde_json::Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_u64().and_then(|value| i64::try_from(value).ok()))
        .or_else(|| value.as_str().and_then(|value| value.trim().parse().ok()))
}

pub(crate) fn value_as_u64(value: &serde_json::Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_i64().and_then(|value| u64::try_from(value).ok()))
        .or_else(|| value.as_str().and_then(|value| value.trim().parse().ok()))
}
