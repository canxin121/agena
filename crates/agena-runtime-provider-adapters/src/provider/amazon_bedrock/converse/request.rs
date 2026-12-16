use std::collections::BTreeMap;

use agena_domain::{AttachmentItem, AttachmentKind, AttachmentSource, Role};
use agena_provider::{CompletionInputRun, CompletionInputToolResultStatus, CompletionRequest};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::provider::{
    utils,
    wire_message::{self, WirePart},
};

use super::super::{ProviderError, is_native_anthropic_model};
use super::ConverseReasoning;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct ConverseRequest {
    #[serde(skip_serializing_if = "Vec::is_empty")]
    system: Vec<SystemBlock>,
    messages: Vec<ConverseMessage>,
    #[serde(skip_serializing_if = "InferenceConfig::is_empty")]
    inference_config: InferenceConfig,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_config: Option<ToolConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    guardrail_config: Option<GuardrailConfig>,
    #[serde(skip_serializing_if = "Option::is_none")]
    additional_model_request_fields: Option<Value>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum SystemBlock {
    Text(String),
    CachePoint(CachePoint),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum MessageRole {
    User,
    Assistant,
}

#[derive(Serialize)]
struct ConverseMessage {
    role: MessageRole,
    content: Vec<ContentBlock>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum ContentBlock {
    Text(String),
    ToolUse(ToolUse),
    ToolResult(ToolResult),
    CachePoint(CachePoint),
    ReasoningContent(ConverseReasoning),
    #[serde(untagged)]
    Media(MediaBlock),
}

#[derive(Serialize)]
struct CachePoint {
    #[serde(rename = "type")]
    kind: &'static str,
}

impl CachePoint {
    fn default_type() -> Self {
        Self { kind: "default" }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolUse {
    tool_use_id: String,
    name: String,
    input: Value,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolResult {
    tool_use_id: String,
    content: Vec<ToolResultContent>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<ToolResultStatus>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum ToolResultContent {
    Json(Value),
    Text(String),
    #[serde(untagged)]
    Media(MediaBlock),
}

#[derive(Serialize)]
#[serde(rename_all = "lowercase")]
enum ToolResultStatus {
    Success,
    Error,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum MediaBlock {
    Image(MediaSource),
    Video(MediaSource),
    Document {
        format: &'static str,
        name: &'static str,
        source: Source,
    },
}

#[derive(Serialize)]
struct MediaSource {
    format: &'static str,
    source: Source,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum Source {
    Bytes(String),
    S3Location { uri: String },
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct InferenceConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    top_p: Option<f32>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    stop_sequences: Vec<String>,
}

impl InferenceConfig {
    fn is_empty(&self) -> bool {
        self.max_tokens.is_none()
            && self.temperature.is_none()
            && self.top_p.is_none()
            && self.stop_sequences.is_empty()
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolConfig {
    tools: Vec<Tool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_choice: Option<ToolChoice>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
enum Tool {
    ToolSpec(ToolSpec),
    CachePoint(CachePoint),
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ToolSpec {
    name: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    description: String,
    input_schema: ToolInputSchema,
}

#[derive(Serialize)]
struct ToolInputSchema {
    json: Value,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum ToolChoice {
    Auto {},
    Any {},
    Tool { name: String },
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct GuardrailConfig {
    #[serde(skip_serializing_if = "Option::is_none")]
    guardrail_identifier: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    guardrail_version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    trace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stream_processing_mode: Option<String>,
}

pub(super) fn build(
    request: &CompletionRequest,
    target_model: &str,
    patch: &mut BTreeMap<String, Value>,
    stream: bool,
) -> Result<ConverseRequest, ProviderError> {
    let nova = target_model.starts_with("amazon.nova-");
    let claude = is_native_anthropic_model(target_model);
    let converse_caches_prompt = matches!(
        target_model,
        "amazon.nova-micro-v1:0"
            | "amazon.nova-lite-v1:0"
            | "amazon.nova-pro-v1:0"
            | "amazon.nova-2-lite-v1:0"
    ) || claude_converse_supports_cache(target_model);
    let mut system = request
        .system
        .iter()
        .filter(|text| !text.trim().is_empty())
        .cloned()
        .map(SystemBlock::Text)
        .collect::<Vec<_>>();
    let mut messages = Vec::<ConverseMessage>::new();

    for run in &request.turns {
        if run.role == Role::System {
            let text = wire_message::project(run)
                .iter()
                .filter(|part| !matches!(part, WirePart::Reasoning { .. }))
                .map(WirePart::as_text_lossy)
                .collect::<String>();
            if let Some(text) = crate::provider::format_inline_system_reminder(&text) {
                push_block(&mut messages, MessageRole::User, ContentBlock::Text(text));
            }
        } else {
            for mut message in project_run(run, nova || claude)? {
                if message.role == MessageRole::User
                    && let Some(previous) = messages.last_mut()
                    && previous.role == MessageRole::User
                {
                    previous.content.append(&mut message.content);
                } else {
                    messages.push(message);
                }
            }
        }
    }

    for message in &mut messages {
        // Bedrock Converse requires toolResult blocks to lead the user turn
        // they belong to; other content in the same turn follows them.
        if message.role == MessageRole::User
            && message
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::ToolResult(_)))
        {
            message
                .content
                .sort_by_key(|block| !matches!(block, ContentBlock::ToolResult(_)));
        }
        if message
            .content
            .iter()
            .any(|block| matches!(block, ContentBlock::Media(MediaBlock::Document { .. })))
            && !message
                .content
                .iter()
                .any(|block| matches!(block, ContentBlock::Text(_)))
        {
            message
                .content
                .push(ContentBlock::Text("See the attached document.".to_owned()));
        }
    }

    if converse_caches_prompt && !system.is_empty() {
        system.push(SystemBlock::CachePoint(CachePoint::default_type()));
    }
    if converse_caches_prompt {
        let stable_index = messages.iter().rposition(|message| {
            message.role == MessageRole::User
                && message
                    .content
                    .iter()
                    .any(|block| matches!(block, ContentBlock::Text(_) | ContentBlock::Media(_)))
        });
        if let Some(index) = stable_index {
            messages[index]
                .content
                .push(ContentBlock::CachePoint(CachePoint::default_type()));
        }
        if claude
            && let Some(index) = messages.len().checked_sub(1)
            && Some(index) != stable_index
            && !messages[index].content.is_empty()
            && !matches!(
                messages[index].content.last(),
                Some(ContentBlock::CachePoint(_))
            )
        {
            messages[index]
                .content
                .push(ContentBlock::CachePoint(CachePoint::default_type()));
        }
    }

    // Only the runtime's Tool API definitions can become tool specifications.
    let tool_choice_override = patch
        .remove("toolConfig")
        .and_then(|config| config.get("toolChoice").cloned());
    let tool_config = if request.disable_tools || request.tool_api_functions.is_empty() {
        None
    } else {
        let tool_choice = decode_override(tool_choice_override, "toolConfig.toolChoice")?
            .or_else(|| (nova || claude).then_some(ToolChoice::Auto {}));
        if let Some(ToolChoice::Tool { name }) = &tool_choice
            && !request
                .tool_api_functions
                .iter()
                .any(|tool| &tool.name == name)
        {
            return Err(ProviderError::Config(
                "Bedrock Converse toolChoice names a tool absent from the request".into(),
            ));
        }
        let mut tools = request
            .tool_api_functions
            .iter()
            .map(|tool| {
                Tool::ToolSpec(ToolSpec {
                    name: tool.name.clone(),
                    description: tool.description.clone(),
                    input_schema: ToolInputSchema {
                        json: tool.input_schema.clone(),
                    },
                })
            })
            .collect::<Vec<_>>();
        if claude && converse_caches_prompt {
            tools.push(Tool::CachePoint(CachePoint::default_type()));
        }
        Some(ToolConfig { tools, tool_choice })
    };

    let mut guardrail_config =
        decode_override::<GuardrailConfig>(patch.remove("guardrailConfig"), "guardrailConfig")?;
    if !stream && let Some(guardrail) = guardrail_config.as_mut() {
        guardrail.stream_processing_mode = None;
    }
    let mut additional_model_request_fields = patch.remove("additionalModelRequestFields");
    // Converse has no common topK field. Nova and Claude accept it in their own parameter objects.
    if let Some(top_k) = request.top_k {
        let default = if nova {
            Some(json!({"inferenceConfig": {"topK": top_k}}))
        } else if claude {
            Some(json!({"top_k": top_k}))
        } else {
            None
        };
        if let Some(mut default) = default {
            if let Some(Value::Object(overrides)) = additional_model_request_fields.as_ref() {
                let overrides: BTreeMap<_, _> = overrides
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect();
                utils::merge_json_object_patch_map(
                    default.as_object_mut().expect("topK is an object"),
                    &overrides,
                );
                additional_model_request_fields = Some(default);
            } else if additional_model_request_fields.is_none() {
                additional_model_request_fields = Some(default);
            }
        }
    }

    if claude
        && let Some(thinking_fields) =
            super::super::anthropic::bedrock_anthropic_converse_thinking_fields(
                target_model,
                request.thinking.as_ref(),
                request.max_output_tokens,
            )?
    {
        match additional_model_request_fields.as_mut() {
            Some(Value::Object(overrides)) => {
                let overrides: BTreeMap<_, _> = overrides
                    .iter()
                    .map(|(key, value)| (key.clone(), value.clone()))
                    .collect();
                let mut fields = thinking_fields;
                utils::merge_json_object_patch_map(
                    fields
                        .as_object_mut()
                        .expect("thinking fields are an object"),
                    &overrides,
                );
                additional_model_request_fields = Some(fields);
            }
            None => additional_model_request_fields = Some(thinking_fields),
            _ => {}
        }
    }

    Ok(ConverseRequest {
        system,
        messages,
        inference_config: InferenceConfig {
            max_tokens: request.max_output_tokens,
            temperature: request.temperature,
            top_p: request.top_p,
            stop_sequences: request.stop_sequences.clone(),
        },
        tool_config,
        guardrail_config,
        additional_model_request_fields,
    })
}

#[cfg(test)]
pub(crate) fn build_json_for_test(
    request: &CompletionRequest,
    target_model: &str,
    patch: &mut BTreeMap<String, Value>,
    stream: bool,
) -> Result<Value, ProviderError> {
    Ok(serde_json::to_value(build(
        request,
        target_model,
        patch,
        stream,
    )?)?)
}

fn decode_override<T: DeserializeOwned>(
    value: Option<Value>,
    field: &str,
) -> Result<Option<T>, ProviderError> {
    value
        .filter(|value| !value.is_null())
        .map(|value| {
            serde_json::from_value(value).map_err(|error| {
                ProviderError::Config(format!("invalid Amazon Bedrock Converse {field}: {error}"))
            })
        })
        .transpose()
}

pub(crate) fn claude_converse_supports_cache(model: &str) -> bool {
    // The Claude 3.0 models predate Bedrock prompt caching.
    is_native_anthropic_model(model)
        && (model.contains("claude-3-5")
            || model.contains("claude-3-7")
            || model.contains("claude-3.5")
            || model.contains("claude-3.7")
            || ["-4-", "-4.", "-5-", "-5."]
                .iter()
                .any(|version| model.contains(version)))
}

fn project_run(
    run: &CompletionInputRun,
    include_tool_result_status: bool,
) -> Result<Vec<ConverseMessage>, ProviderError> {
    let mut messages = Vec::new();
    let role = if run.role == Role::Assistant {
        MessageRole::Assistant
    } else {
        MessageRole::User
    };
    let mut reasoning = super::reasoning_from_history(run).into_iter().peekable();
    let mut block_index = 0;
    for part in wire_message::project(run) {
        // Keep indexed Bedrock reasoning at its original content boundary. Legacy
        // Invoke thinking has no index and is replayed before the visible blocks.
        while reasoning
            .peek()
            .is_some_and(|(index, _)| index.is_none_or(|index| index <= block_index))
        {
            let (_, block) = reasoning.next().expect("a replay block is available");
            push_block(&mut messages, role, ContentBlock::ReasoningContent(block));
            block_index += 1;
        }
        let (role, block) = match part {
            WirePart::Text { text } | WirePart::SystemMessage { text } if !text.is_empty() => {
                (role, ContentBlock::Text(text))
            }
            WirePart::Attachment { item } if role == MessageRole::User => {
                (role, attachment_block(&item)?)
            }
            WirePart::Attachment { item } => {
                (role, ContentBlock::Text(wire_message::hint_text(&item)))
            }
            WirePart::ToolCall {
                id,
                function,
                arguments_json,
            } => (
                MessageRole::Assistant,
                ContentBlock::ToolUse(ToolUse {
                    tool_use_id: id,
                    name: function.function_name().to_owned(),
                    input: serde_json::from_str::<Value>(&arguments_json)
                        .ok()
                        .filter(Value::is_object)
                        .unwrap_or_else(|| json!({})),
                }),
            ),
            WirePart::ToolResult {
                tool_call_id,
                output_json,
                status,
                attachments,
                ..
            } => (
                MessageRole::User,
                ContentBlock::ToolResult(tool_result(
                    tool_call_id,
                    output_json,
                    status,
                    &attachments,
                    include_tool_result_status,
                )?),
            ),
            WirePart::Reasoning { .. } | WirePart::Text { .. } | WirePart::SystemMessage { .. } => {
                continue;
            }
        };
        push_block(&mut messages, role, block);
        block_index += 1;
    }
    for (_, block) in reasoning {
        push_block(&mut messages, role, ContentBlock::ReasoningContent(block));
    }
    Ok(messages)
}

fn push_block(messages: &mut Vec<ConverseMessage>, role: MessageRole, block: ContentBlock) {
    if let Some(message) = messages.last_mut()
        && message.role == role
    {
        message.content.push(block);
    } else {
        messages.push(ConverseMessage {
            role,
            content: vec![block],
        });
    }
}

fn tool_result(
    tool_use_id: String,
    output: String,
    status: CompletionInputToolResultStatus,
    attachments: &[AttachmentItem],
    include_status: bool,
) -> Result<ToolResult, ProviderError> {
    let output_block = match serde_json::from_str(&output) {
        Ok(value) => ToolResultContent::Json(value),
        Err(_) => ToolResultContent::Text(if output.is_empty() {
            "(empty tool result)".to_owned()
        } else {
            output
        }),
    };
    let mut content = vec![output_block];
    for attachment in attachments {
        content.push(match attachment_block(attachment)? {
            ContentBlock::Media(block) => ToolResultContent::Media(block),
            ContentBlock::Text(text) => ToolResultContent::Text(text),
            _ => unreachable!("attachment projection only produces media or text"),
        });
    }
    let status = include_status.then_some(match status {
        CompletionInputToolResultStatus::Completed => ToolResultStatus::Success,
        CompletionInputToolResultStatus::Failed | CompletionInputToolResultStatus::Cancelled => {
            ToolResultStatus::Error
        }
    });
    Ok(ToolResult {
        tool_use_id,
        content,
        status,
    })
}

fn attachment_block(item: &AttachmentItem) -> Result<ContentBlock, ProviderError> {
    let Some((format, source)) = media_source(item)? else {
        return Ok(ContentBlock::Text(
            wire_message::attachment_text(item).unwrap_or_else(|| wire_message::hint_text(item)),
        ));
    };
    let source = match source {
        MediaBytes::Inline(data) => Source::Bytes(data.to_owned()),
        MediaBytes::S3(uri) => Source::S3Location {
            uri: uri.to_owned(),
        },
    };
    let block = match item.kind {
        AttachmentKind::Image => MediaBlock::Image(MediaSource { format, source }),
        AttachmentKind::Video => MediaBlock::Video(MediaSource { format, source }),
        AttachmentKind::Pdf | AttachmentKind::File => MediaBlock::Document {
            format,
            name: "Document",
            source,
        },
        AttachmentKind::Audio => unreachable!("Converse has no audio input block"),
    };
    Ok(ContentBlock::Media(block))
}

pub(in crate::provider::amazon_bedrock) fn validate_media(
    items: &[AttachmentItem],
) -> Result<(), ProviderError> {
    for item in items {
        media_source(item)?;
    }
    Ok(())
}

enum MediaBytes<'a> {
    Inline(&'a str),
    S3(&'a str),
}

fn media_source(
    item: &AttachmentItem,
) -> Result<Option<(&'static str, MediaBytes<'_>)>, ProviderError> {
    if matches!(
        item.source,
        AttachmentSource::LocalPath { .. } | AttachmentSource::Unavailable { .. }
    ) {
        return Ok(None);
    }
    let mime = wire_message::normalized_mime(&item.mime);
    let invalid = || {
        ProviderError::Config(format!(
            "Amazon Bedrock Converse cannot send {} ({mime}) as native media",
            item.summary_label(),
        ))
    };
    let Some(format) = media_format(item.kind, &mime) else {
        if item.kind == AttachmentKind::File && wire_message::attachment_is_text_like(item) {
            return Ok(None);
        }
        return Err(invalid());
    };
    let source = if let Some((embedded, bytes)) = wire_message::base64_with_mime_ref(item) {
        if embedded != mime {
            return Err(invalid());
        }
        MediaBytes::Inline(bytes)
    } else if let AttachmentSource::Url { url } = &item.source
        && url
            .strip_prefix("s3://")
            .and_then(|path| path.split_once('/'))
            .is_some_and(|(bucket, key)| !bucket.is_empty() && !key.is_empty())
    {
        MediaBytes::S3(url)
    } else {
        return Err(invalid());
    };
    Ok(Some((format, source)))
}

fn media_format(kind: AttachmentKind, mime: &str) -> Option<&'static str> {
    Some(match (kind, mime) {
        (AttachmentKind::Image, "image/png") => "png",
        (AttachmentKind::Image, "image/jpeg") => "jpeg",
        (AttachmentKind::Image, "image/gif") => "gif",
        (AttachmentKind::Image, "image/webp") => "webp",
        (AttachmentKind::Pdf | AttachmentKind::File, "application/pdf") => "pdf",
        (AttachmentKind::File, "text/csv") => "csv",
        (AttachmentKind::File, "application/msword") => "doc",
        (
            AttachmentKind::File,
            "application/vnd.openxmlformats-officedocument.wordprocessingml.document",
        ) => "docx",
        (AttachmentKind::File, "application/vnd.ms-excel") => "xls",
        (
            AttachmentKind::File,
            "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet",
        ) => "xlsx",
        (AttachmentKind::File, "text/html") => "html",
        (AttachmentKind::File, "text/plain") => "txt",
        (AttachmentKind::File, "text/markdown") => "md",
        (AttachmentKind::Video, "video/x-matroska" | "video/matroska") => "mkv",
        (AttachmentKind::Video, "video/quicktime") => "mov",
        (AttachmentKind::Video, "video/mp4") => "mp4",
        (AttachmentKind::Video, "video/webm") => "webm",
        (AttachmentKind::Video, "video/x-flv") => "flv",
        (AttachmentKind::Video, "video/mpeg") => "mpeg",
        (AttachmentKind::Video, "video/mpg") => "mpg",
        (AttachmentKind::Video, "video/x-ms-wmv") => "wmv",
        (AttachmentKind::Video, "video/3gpp") => "three_gp",
        _ => return None,
    })
}
