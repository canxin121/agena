use std::collections::{BTreeMap, HashMap, HashSet};

use agena_provider::{
    CompletionFinishReason, CompletionStreamEvent, CompletionToolCall, CompletionUsage,
    GeminiCodeExecutionResult, GeminiContent, GeminiExecutableCode, GeminiFileData,
    GeminiInlineData, GeminiPart, GeminiPromptFeedback, GeminiUsageMetadata, ProviderErrorKind,
    gemini_usage_to_completion,
};
use agena_runtime_provider::StreamAccumulatorBudget;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::protocol::{
    GoogleRpcError, media_markdown_label, synthetic_call_id, valid_file_uri,
    valid_inline_media_data, valid_media_mime,
};
use super::{ModelId, PROVIDER_ID, ProviderError, ProviderId, utils, wire_message};

const REPLAY_PARTS_KEY: &str = "$generate_content_parts";

fn deserialize_null_default<'de, D, T>(deserializer: D) -> Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de> + Default,
{
    Ok(Option::<T>::deserialize(deserializer)?.unwrap_or_default())
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GenerateResponse {
    pub error: Option<GoogleRpcError>,
    pub prompt_feedback: Option<GeminiPromptFeedback>,
    #[serde(default, deserialize_with = "deserialize_null_default")]
    pub candidates: Vec<GenerateCandidate>,
    pub usage_metadata: Option<GeminiUsageMetadata>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct GenerateCandidate {
    index: Option<u32>,
    content: Option<GeminiContent>,
    finish_reason: Option<String>,
    finish_message: Option<String>,
    safety_ratings: Option<Value>,
    grounding_metadata: Option<Value>,
}

#[derive(Default)]
pub(super) struct GenerateProjection {
    pub output: GeminiOutput,
    pub finish_reason: Option<CompletionFinishReason>,
    candidate_index: Option<u32>,
    pub blocked: bool,
}

impl GenerateProjection {
    pub(super) fn project(
        &mut self,
        response: GenerateResponse,
        model: &str,
    ) -> Result<Vec<OutputPart>, ProviderError> {
        if let Some(error) = response.error {
            return Err(error.stream_error(PROVIDER_ID, model));
        }
        self.output.update_usage(response.usage_metadata);
        if let Some(feedback) = response.prompt_feedback {
            if let Some(ratings) = feedback.safety_ratings {
                self.output
                    .metadata
                    .insert("prompt_safety_ratings".into(), Value::Array(ratings));
            }
            if let Some(reason) = feedback.block_reason.filter(|reason| {
                !reason.trim().is_empty()
                    && !reason.eq_ignore_ascii_case("BLOCK_REASON_UNSPECIFIED")
            }) {
                self.finish_reason = Some(if reason.eq_ignore_ascii_case("RECITATION") {
                    CompletionFinishReason::Refusal
                } else {
                    CompletionFinishReason::ContentFilter
                });
                self.output
                    .metadata
                    .insert("block_reason".into(), Value::String(reason));
                if let Some(message) = feedback.block_reason_message {
                    self.output
                        .metadata
                        .insert("block_reason_message".into(), Value::String(message));
                }
                self.blocked = true;
            }
        }
        if self.blocked {
            return Ok(Vec::new());
        }
        if response.candidates.len() > 1 {
            return Err(candidate_error("Gemini returned more than one candidate"));
        }
        let Some(candidate) = response.candidates.into_iter().next() else {
            return Ok(Vec::new());
        };
        if let Some(index) = candidate.index {
            if let Some(prior) = self.candidate_index
                && prior != index
            {
                return Err(candidate_error(format!(
                    "Gemini changed the candidate index from {prior} to {index}"
                )));
            }
            self.candidate_index = Some(index);
        }
        if let Some(reason) = candidate.finish_reason.as_deref().map(str::trim) {
            let normalized = reason.to_ascii_uppercase();
            match normalized.as_str() {
                "" | "FINISH_REASON_UNSPECIFIED" => {}
                "MALFORMED_FUNCTION_CALL" => {
                    let mut message = "Gemini finished with MALFORMED_FUNCTION_CALL".to_owned();
                    if let Some(detail) = candidate
                        .finish_message
                        .filter(|text| !text.trim().is_empty())
                    {
                        message.push_str(" — ");
                        message.push_str(&detail);
                    }
                    return Err(ProviderError::classified(
                        PROVIDER_ID,
                        ProviderErrorKind::ToolProtocolViolation,
                        message,
                        false,
                    ));
                }
                _ => {
                    self.finish_reason = match normalized.as_str() {
                        "RECITATION" | "IMAGE_RECITATION" => Some(CompletionFinishReason::Refusal),
                        "BLOCKLIST"
                        | "PROHIBITED_CONTENT"
                        | "SPII"
                        | "IMAGE_SAFETY"
                        | "IMAGE_PROHIBITED_CONTENT" => Some(CompletionFinishReason::ContentFilter),
                        _ => CompletionFinishReason::from_provider(Some(reason)),
                    };
                    if let Some(message) = candidate.finish_message {
                        self.output
                            .metadata
                            .insert("finish_message".into(), Value::String(message));
                    }
                }
            }
        }
        if let Some(ratings) = candidate.safety_ratings {
            self.output
                .metadata
                .insert("safety_ratings".into(), ratings);
        }
        self.output.set_grounding(candidate.grounding_metadata);
        self.output.project(candidate.content)
    }
}

fn candidate_error(message: impl Into<String>) -> ProviderError {
    ProviderError::classified(
        PROVIDER_ID,
        ProviderErrorKind::MalformedResponse,
        message,
        false,
    )
}

pub(super) enum OutputPart {
    Text(String),
    Thought(String),
    Call(CompletionToolCall),
}

impl OutputPart {
    pub(super) fn stream_event(
        self,
        provider_id: &ProviderId,
        model: &ModelId,
    ) -> CompletionStreamEvent {
        let provider_id = provider_id.clone();
        let model = model.clone();
        match self {
            Self::Text(delta) => CompletionStreamEvent::TextDelta {
                provider_id,
                model,
                delta,
            },
            Self::Thought(delta) => CompletionStreamEvent::ThinkingDelta {
                provider_id,
                model,
                delta,
            },
            Self::Call(CompletionToolCall::Function {
                id,
                name,
                arguments_json,
            }) => CompletionStreamEvent::ToolCallDelta {
                provider_id,
                model,
                stream_key: id.clone(),
                id: Some(id),
                name: Some(name),
                arguments_delta: arguments_json,
            },
        }
    }
}

pub(super) struct GeminiOutput {
    metadata: Map<String, Value>,
    signatures: Map<String, Value>,
    replay: Vec<ReplayPart>,
    retain_replay: bool,
    emitted_calls: HashSet<String>,
    usage: Option<GeminiUsageMetadata>,
    budget: StreamAccumulatorBudget,
}

impl Default for GeminiOutput {
    fn default() -> Self {
        Self {
            metadata: Map::new(),
            signatures: Map::new(),
            replay: Vec::new(),
            retain_replay: false,
            emitted_calls: HashSet::new(),
            usage: None,
            budget: StreamAccumulatorBudget::new(64 * 1024 * 1024, 1_048_576),
        }
    }
}

impl GeminiOutput {
    pub(super) fn project(
        &mut self,
        content: Option<GeminiContent>,
    ) -> Result<Vec<OutputPart>, ProviderError> {
        let Some(content) = content else {
            return Ok(Vec::new());
        };
        let mut events = Vec::with_capacity(content.parts.len());
        for part in content.parts {
            let signature = part
                .thought_signature
                .filter(|value| !value.trim().is_empty());
            if let Some(call) = part.function_call {
                let arguments_json =
                    super::gemini_tool_call_arguments_json(&call, "generateContent")?;
                let id = utils::normalize_optional_text(call.id).unwrap_or_else(synthetic_call_id);
                self.budget
                    .charge(
                        id.len()
                            .saturating_add(signature.as_ref().map_or(0, String::len)),
                        1,
                    )
                    .map_err(|error| utils::json_stream_error(PROVIDER_ID, error))?;
                if let Some(signature) = signature {
                    self.signatures.insert(id.clone(), Value::String(signature));
                }
                if self.emitted_calls.insert(id.clone()) {
                    self.retain_replay = true;
                    self.replay.push(ReplayPart {
                        kind: ReplayKind::Call { id: id.clone() },
                        thought: part.thought,
                        signature: None,
                        span: PartSpan::default(),
                    });
                    events.push(OutputPart::Call(CompletionToolCall::Function {
                        id,
                        name: call.name,
                        arguments_json,
                    }));
                }
                continue;
            }

            let (kind, text, span) = if let Some(text) = part.text {
                let span = PartSpan {
                    bytes: text.len(),
                    ..PartSpan::default()
                };
                (ReplayKind::Text, text, span)
            } else if let Some(code) = part.executable_code {
                let language = if code.language == "PYTHON" {
                    "python"
                } else {
                    "text"
                };
                let (text, span) = fenced_text(language, &code.code, "");
                (
                    ReplayKind::Code {
                        language: code.language,
                    },
                    text,
                    span,
                )
            } else if let Some(result) = part.code_execution_result {
                let label = match result.outcome.as_str() {
                    "OUTCOME_FAILED" => "Code execution failed.\n",
                    "OUTCOME_DEADLINE_EXCEEDED" => "Code execution timed out.\n",
                    _ => "",
                };
                let (text, span) = fenced_text("text", &result.output, label);
                (
                    ReplayKind::CodeResult {
                        outcome: result.outcome,
                    },
                    text,
                    span,
                )
            } else if let Some(data) = part.inline_data {
                if !valid_media_mime(&data.mime_type) || !valid_inline_media_data(&data.data) {
                    return Err(candidate_error("Gemini returned invalid inlineData"));
                }
                let label = media_markdown_label(&data.mime_type);
                let prefix = format!("\n{label}(data:{};base64,", data.mime_type);
                let (text, span) = render_payload(prefix, &data.data, ")\n");
                (
                    ReplayKind::InlineData {
                        mime_type: data.mime_type,
                    },
                    text,
                    span,
                )
            } else if let Some(data) = part.file_data {
                if !valid_file_uri(&data.file_uri) {
                    return Err(candidate_error("Gemini returned invalid fileData URI"));
                }
                let label = media_markdown_label(data.mime_type.as_deref().unwrap_or_default());
                let (text, span) = render_payload(format!("\n{label}(<"), &data.file_uri, ">)\n");
                (
                    ReplayKind::FileData {
                        mime_type: data.mime_type,
                    },
                    text,
                    span,
                )
            } else if signature.is_some() {
                (ReplayKind::Signature, String::new(), PartSpan::default())
            } else {
                continue;
            };
            if signature.is_some() || !matches!(kind, ReplayKind::Text) {
                self.retain_replay = true;
            }
            self.budget
                .charge(
                    span.bytes
                        .saturating_add(signature.as_ref().map_or(0, String::len)),
                    1,
                )
                .map_err(|error| utils::json_stream_error(PROVIDER_ID, error))?;
            let replay = ReplayPart {
                kind,
                thought: part.thought,
                signature,
                span,
            };
            if let Some(previous) = self.replay.last_mut()
                && matches!(previous.kind, ReplayKind::Text)
                && matches!(replay.kind, ReplayKind::Text)
                && previous.signature.is_none()
                && replay.signature.is_none()
                && previous.thought == replay.thought
            {
                previous.span.bytes += replay.span.bytes;
            } else {
                self.replay.push(replay);
            }
            if !text.is_empty() {
                events.push(if part.thought == Some(true) {
                    OutputPart::Thought(text)
                } else {
                    OutputPart::Text(text)
                });
            }
        }
        Ok(events)
    }

    pub(super) fn saw_tool_calls(&self) -> bool {
        !self.emitted_calls.is_empty()
    }

    pub(super) fn set_grounding(&mut self, grounding: Option<Value>) {
        if let Some(grounding) = grounding {
            self.metadata.insert("grounding_metadata".into(), grounding);
        }
    }

    pub(super) fn update_usage(&mut self, usage: Option<GeminiUsageMetadata>) {
        let Some(mut usage) = usage else { return };
        if let Some(previous) = self.usage.take() {
            usage.prompt_token_count = usage.prompt_token_count.or(previous.prompt_token_count);
            usage.candidates_token_count = usage
                .candidates_token_count
                .or(previous.candidates_token_count);
            usage.thoughts_token_count =
                usage.thoughts_token_count.or(previous.thoughts_token_count);
            usage.cached_content_token_count = usage
                .cached_content_token_count
                .or(previous.cached_content_token_count);
            usage.tool_use_prompt_token_count = usage
                .tool_use_prompt_token_count
                .or(previous.tool_use_prompt_token_count);
            usage.total_token_count = usage.total_token_count.or(previous.total_token_count);
            usage.response_token_count =
                usage.response_token_count.or(previous.response_token_count);
        }
        self.usage = Some(usage);
    }

    pub(super) fn finish(
        mut self,
    ) -> Result<(Option<CompletionUsage>, Option<Value>), ProviderError> {
        if self.retain_replay {
            // Session replay state persists string entries in this namespace.
            // Store the part layout and reuse text/media already in the transcript.
            self.signatures.insert(
                REPLAY_PARTS_KEY.into(),
                Value::String(serde_json::to_string(&self.replay)?),
            );
        }
        if !self.signatures.is_empty() {
            self.metadata.insert(
                "gemini_thought_signatures".into(),
                Value::Object(self.signatures),
            );
        }
        Ok((
            self.usage.map(gemini_usage_to_completion),
            (!self.metadata.is_empty()).then_some(Value::Object(self.metadata)),
        ))
    }
}

#[derive(Deserialize, Serialize)]
struct ReplayPart {
    kind: ReplayKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    thought: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    signature: Option<String>,
    span: PartSpan,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum ReplayKind {
    Text,
    Call { id: String },
    Code { language: String },
    CodeResult { outcome: String },
    InlineData { mime_type: String },
    FileData { mime_type: Option<String> },
    Signature,
}

#[derive(Default, Deserialize, Serialize)]
struct PartSpan {
    bytes: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    prefix: usize,
    #[serde(default, skip_serializing_if = "is_zero")]
    suffix: usize,
}

fn is_zero(value: &usize) -> bool {
    *value == 0
}

fn fenced_text(language: &str, text: &str, label: &str) -> (String, PartSpan) {
    let fence_len = text.split(|ch| ch != '`').map(str::len).max().unwrap_or(0) + 1;
    let fence = "`".repeat(fence_len.max(3));
    render_payload(
        format!("\n{label}{fence}{language}\n"),
        text,
        &format!("\n{fence}\n"),
    )
}

fn render_payload(mut prefix: String, data: &str, suffix: &str) -> (String, PartSpan) {
    let prefix_len = prefix.len();
    prefix.reserve(data.len() + suffix.len());
    prefix.push_str(data);
    prefix.push_str(suffix);
    let span = PartSpan {
        bytes: prefix.len(),
        prefix: prefix_len,
        suffix: suffix.len(),
    };
    (prefix, span)
}

pub(super) fn replay_model_parts(
    signatures: &BTreeMap<String, String>,
    projected: &[wire_message::WirePart],
) -> Option<Vec<GeminiPart>> {
    let layout: Vec<ReplayPart> = serde_json::from_str(signatures.get(REPLAY_PARTS_KEY)?).ok()?;
    let mut text = String::new();
    let mut thoughts = String::new();
    let mut calls = HashMap::new();
    for part in projected {
        match part {
            wire_message::WirePart::Text { text: delta } => text.push_str(delta),
            wire_message::WirePart::Reasoning { text: delta } => thoughts.push_str(delta),
            wire_message::WirePart::ToolCall {
                id,
                function,
                arguments_json,
            } => {
                calls.insert(id.as_str(), (function.function_name(), arguments_json));
            }
            // Tool results are projected in the following user turn.
            wire_message::WirePart::ToolResult { .. } => {}
            _ => return None,
        }
    }
    let (mut text, mut thoughts) = (text.as_str(), thoughts.as_str());
    let mut parts = Vec::with_capacity(layout.len());
    for part in layout {
        let source = if part.thought == Some(true) {
            &mut thoughts
        } else {
            &mut text
        };
        let (rendered, tail) = source.split_at_checked(part.span.bytes)?;
        *source = tail;
        let data = rendered.get(part.span.prefix..rendered.len().checked_sub(part.span.suffix)?)?;
        let mut wire = GeminiPart {
            thought: part.thought,
            thought_signature: part.signature,
            ..GeminiPart::default()
        };
        match part.kind {
            ReplayKind::Text => wire.text = Some(data.to_owned()),
            ReplayKind::Call { id } => {
                let (name, arguments) = calls.remove(id.as_str())?;
                wire.thought_signature = signatures.get(&id).cloned();
                wire.function_call = Some(agena_provider::GeminiFunctionCall {
                    id: Some(id),
                    name: name.to_owned(),
                    args: super::parse_json_or_object(arguments),
                });
            }
            ReplayKind::Code { language } => {
                wire.executable_code = Some(GeminiExecutableCode {
                    language,
                    code: data.to_owned(),
                });
            }
            ReplayKind::CodeResult { outcome } => {
                wire.code_execution_result = Some(GeminiCodeExecutionResult {
                    outcome,
                    output: data.to_owned(),
                });
            }
            ReplayKind::InlineData { mime_type } => {
                wire.inline_data = Some(GeminiInlineData {
                    mime_type,
                    data: data.to_owned(),
                });
            }
            ReplayKind::FileData { mime_type } => {
                wire.file_data = Some(GeminiFileData {
                    mime_type,
                    file_uri: data.to_owned(),
                });
            }
            ReplayKind::Signature => {}
        }
        parts.push(wire);
    }
    (text.is_empty() && thoughts.is_empty() && calls.is_empty()).then_some(parts)
}
