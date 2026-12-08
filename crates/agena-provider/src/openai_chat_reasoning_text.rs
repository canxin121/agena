use serde_json::Value;

use crate::{ChatDeltaOrMessage, openai_chat_extract_text};

/// Extracts concatenated reasoning text from OpenAI-compatible reasoning payload fields.
pub fn openai_chat_extract_reasoning_text(
    reasoning_content: Option<&Value>,
    reasoning_details: Option<&Value>,
    reasoning_text: Option<&Value>,
) -> Option<String> {
    [
        reasoning_content.map(openai_chat_extract_text),
        reasoning_details.map(extract_reasoning_details_text),
        reasoning_text.map(openai_chat_extract_text),
    ]
    .into_iter()
    .flatten()
    .find(|text| !text.trim().is_empty())
}

/// Returns the wire field name (`reasoning_content` or `reasoning_details`) carrying reasoning data.
pub fn openai_chat_reasoning_field(
    reasoning_content: Option<&Value>,
    reasoning_details: Option<&Value>,
) -> Option<&'static str> {
    if reasoning_content.is_some_and(reasoning_field_value_is_meaningful) {
        Some("reasoning_content")
    } else if reasoning_details.is_some_and(reasoning_field_value_is_meaningful) {
        Some("reasoning_details")
    } else {
        None
    }
}

fn reasoning_field_value_is_meaningful(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::String(value) => !value.trim().is_empty(),
        Value::Array(value) => !value.is_empty(),
        Value::Object(value) => !value.is_empty(),
        Value::Bool(_) | Value::Number(_) => true,
    }
}

/// Returns the reasoning wire field name present on a `ChatDeltaOrMessage`, if any.
pub fn openai_chat_reasoning_field_from_delta(value: &ChatDeltaOrMessage) -> Option<&'static str> {
    openai_chat_reasoning_field(
        value.reasoning_content.as_ref(),
        value.reasoning_details.as_ref(),
    )
}

fn extract_reasoning_details_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        Value::Array(items) => items.iter().map(extract_reasoning_details_text).collect(),
        Value::Object(item) => item
            .get("text")
            .or_else(|| item.get("summary"))
            .map(extract_reasoning_details_text)
            .unwrap_or_default(),
        _ => String::new(),
    }
}
