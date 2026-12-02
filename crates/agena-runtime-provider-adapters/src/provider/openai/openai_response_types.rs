use agena_provider::{OpenAiIncompleteDetails, OpenAiOutputContent, OpenAiReasoningSummaryContent};
use serde_json::{Map, Value};
use std::collections::HashMap;

use super::{
    CompletionFinishReason, Deserialize, ModelInputModality, ProviderError, chat_wire,
    prompt_cache, utils, wire_message,
};

pub(super) use agena_provider::OpenAiUsage;

#[derive(Debug, Default, Deserialize)]
pub(super) struct OpenAiResponsesResponse {
    pub(super) id: Option<String>,
    pub(super) model: Option<String>,
    pub(super) output_text: Option<String>,
    pub(super) refusal: Option<String>,
    pub(super) output: Option<Vec<OpenAiOutputItem>>,
    pub(super) annotations: Option<Vec<Value>>,
    pub(super) stop_reason: Option<String>,
    pub(super) status: Option<String>,
    pub(super) error: Option<Value>,
    pub(super) incomplete_details: Option<OpenAiIncompleteDetails>,
    pub(super) status_details: Option<OpenAiIncompleteDetails>,
    pub(super) usage: Option<OpenAiUsage>,
    pub(super) end_turn: Option<bool>,
}

impl OpenAiResponsesResponse {
    pub(super) fn validate_unary_status(&self, provider_id: &str) -> Result<(), ProviderError> {
        if let Some(error) =
            responses_failed(provider_id, self.status.as_deref(), self.error.as_ref())?
        {
            return Err(error);
        }
        if let Some(status) = &self.status
            && !matches!(status.as_str(), "completed" | "incomplete")
        {
            return Err(malformed_response(
                provider_id,
                "non-terminal Responses status in a unary response",
            ));
        }
        Ok(())
    }

    pub(super) fn finish_reason(&self, incomplete: bool) -> Option<&str> {
        let stop = self.stop_reason.as_deref();
        let detail = self
            .incomplete_details
            .as_ref()
            .and_then(|details| details.reason.as_deref());
        let status = self
            .status_details
            .as_ref()
            .and_then(|details| details.reason.as_deref());
        let reasons = if incomplete {
            [detail, status, stop]
        } else {
            [stop, detail, status]
        };
        reasons
            .into_iter()
            .flatten()
            .find(|reason| !reason.trim().is_empty())
    }
}

pub(super) fn responses_failed(
    provider_id: &str,
    status: Option<&str>,
    error: Option<&Value>,
) -> Result<Option<ProviderError>, ProviderError> {
    if !matches!(status, Some("failed" | "cancelled")) && error.is_none() {
        return Ok(None);
    }
    utils::responses_stream_error(
        provider_id,
        &serde_json::json!({
            "type": "response.failed",
            "response": { "error": error, "status": status },
        }),
    )
}

#[derive(Debug, Deserialize)]
pub(super) struct OpenAiOutputItem {
    #[serde(rename = "type")]
    pub(super) kind: String,
    pub(super) id: Option<String>,
    pub(super) status: Option<String>,
    pub(super) call_id: Option<String>,
    pub(super) namespace: Option<String>,
    pub(super) name: Option<String>,
    pub(super) arguments: Option<String>,
    pub(super) content: Option<Vec<OpenAiOutputContent>>,
    pub(super) summary: Option<Vec<OpenAiReasoningSummaryContent>>,
    pub(super) encrypted_content: Option<String>,
    #[serde(flatten)]
    pub(super) extra: Map<String, Value>,
}

impl OpenAiOutputItem {
    pub(super) fn is_hosted_tool(&self) -> bool {
        matches!(
            self.kind.as_str(),
            "web_search_call"
                | "file_search_call"
                | "code_interpreter_call"
                | "image_generation_call"
        )
    }

    pub(super) fn into_hosted_payload(self) -> Value {
        let mut fields = self.extra;
        fields.insert("type".to_owned(), self.kind.into());
        for (name, value) in [("id", self.id), ("status", self.status)] {
            if let Some(value) = value {
                fields.insert(name.to_owned(), value.into());
            }
        }
        Value::Object(fields)
    }
}

pub(super) fn responses_reasoning_item(
    encrypted_content: Option<String>,
    summary: impl IntoIterator<Item = String>,
    content: impl IntoIterator<Item = String>,
) -> Option<Value> {
    let encrypted_content = utils::normalize_optional_text(encrypted_content);
    let summary = summary
        .into_iter()
        .filter(|text| !text.trim().is_empty())
        .collect::<Vec<_>>();
    let mut content = content
        .into_iter()
        .filter(|text| !text.trim().is_empty())
        .collect::<Vec<_>>();
    if content.is_empty() && encrypted_content.is_none() {
        content.clone_from(&summary);
    }
    if encrypted_content.is_none() && content.is_empty() {
        return None;
    }
    let mut item = serde_json::json!({
        "type": "reasoning",
        "summary": summary.into_iter().map(|text| serde_json::json!({
            "type": "summary_text", "text": text,
        })).collect::<Vec<_>>(),
    });
    if let Some(encrypted_content) = encrypted_content {
        item["encrypted_content"] = encrypted_content.into();
    }
    if !content.is_empty() {
        item["content"] = Value::Array(
            content
                .into_iter()
                .map(|text| {
                    serde_json::json!({
                        "type": "reasoning_text", "text": text,
                    })
                })
                .collect(),
        );
    }
    Some(item)
}

pub(super) fn finish_reason_with_refusal(
    reason: Option<CompletionFinishReason>,
    refused: bool,
    saw_tool_call: bool,
) -> Option<CompletionFinishReason> {
    if refused && matches!(reason, None | Some(CompletionFinishReason::Stop)) {
        return Some(CompletionFinishReason::Refusal);
    }
    CompletionFinishReason::normalize_with_tool_calls(reason, saw_tool_call)
}

pub(super) fn malformed_response(provider_id: &str, message: &str) -> ProviderError {
    ProviderError::classified(
        provider_id,
        agena_provider::ProviderErrorKind::MalformedResponse,
        message,
        false,
    )
}

pub(super) fn metadata_with_annotations(
    metadata: Option<Value>,
    annotations: Vec<Value>,
) -> Option<Value> {
    if annotations.is_empty() {
        return metadata;
    }
    let mut unique = HashMap::with_capacity(annotations.len());
    for (index, annotation) in annotations.into_iter().enumerate() {
        unique.entry(annotation).or_insert(index);
    }
    let mut annotations = unique.into_iter().collect::<Vec<_>>();
    annotations.sort_unstable_by_key(|(_, index)| *index);
    let annotations = annotations
        .into_iter()
        .map(|(annotation, _)| annotation)
        .collect();
    utils::merge_provider_metadata(
        metadata,
        Some(Value::Object(Map::from_iter([(
            "annotations".to_owned(),
            Value::Array(annotations),
        )]))),
    )
}

pub(super) fn apply_chat_prompt_cache_hints(messages: &mut [chat_wire::ChatMessage]) {
    let flags = messages
        .iter()
        .map(|message| message.role == "system")
        .collect::<Vec<_>>();
    for index in prompt_cache::select_cache_target_indices(flags.as_slice()) {
        if let Some(message) = messages.get_mut(index) {
            message.copilot_cache_control = Some(prompt_cache::PromptCacheControl::ephemeral());
        }
    }
}

pub(super) fn session_text_lossy(
    run: &agena_provider::CompletionInputRun,
    projected_parts: &[wire_message::WirePart],
) -> String {
    if projected_parts.is_empty() {
        run.as_text_lossy()
    } else {
        wire_message::parts_text_lossy(projected_parts)
    }
}

pub(super) fn model_supports_input_modality(
    input_modality: &str,
    modality: ModelInputModality,
) -> bool {
    let normalized = input_modality.trim().to_ascii_lowercase();
    match modality {
        ModelInputModality::Text => normalized == "text",
        ModelInputModality::Image => normalized == "image",
        ModelInputModality::Document => normalized == "document",
        ModelInputModality::Audio => normalized == "audio",
        ModelInputModality::Video => normalized == "video",
        ModelInputModality::File => normalized == "file",
    }
}

pub(super) fn clamp_u64_to_u32(value: u64) -> u32 {
    value.min(u32::MAX as u64) as u32
}
