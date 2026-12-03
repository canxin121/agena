use agena_domain::{ContentField, ContentFormat, ContentKind, RawOutput, ToolInvocation};
use agena_provider::{CompletionInputAttachment, CompletionInputPart};
use agena_storage::kernel::{
    ContentStreamView, EntryId, KernelReader, PromptTool, ReadBudget, Result, SessionId, ToolStart,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};

use super::{TOOL_PREVIEW_BYTES, invalid, read_text, tool_content};
use crate::session::kernel::{json as bounded_json, media};

const MODEL_RESULT_BYTES: usize = 50 * 1024;
const SHELL_DEFAULT_BYTES: usize = 16 * 1024;
const RESULT_FACTS: &[&str] = &[
    "exit_code",
    "status",
    "phase",
    "truncated",
    "has_more",
    "next_offset",
    "next_cursor",
    "next_position",
    "next_byte_offset",
    "next_event_offset",
    "last_seq",
    "dropped_bytes",
    "output_resource",
    "post_edit_validation",
    "completion_reason",
    "read_info",
    "pagination",
    "completeness",
    "complete",
    "completed",
    "scan_complete",
    "scan_truncated",
    "text_truncated",
    "diff_truncated",
    "process_id",
    "timed_out",
    "operation_id",
    "code",
    "applied",
    "retryable",
    "offset",
    "retained_start",
    "output_complete",
    "capture_loss",
    "outcome",
    "receipt",
    "result_count",
    "total",
];

pub(in crate::session) fn is_shell_exec(name: &str) -> bool {
    matches!(name, "agena.shell.exec" | "shell.exec" | "agena_shell_exec")
}

pub(in crate::session) fn root_json_field(field: &ContentField) -> bool {
    field.pointer.is_empty()
        && field.format == ContentFormat::Json
        && field.resource.kind == ContentKind::Text
}

pub(in crate::session) fn result_facts(payload: &Value, shell: bool) -> Option<Value> {
    let mut fields = Map::new();
    let mut remaining = 32 * 1024;
    for &key in RESULT_FACTS {
        let limit = match key {
            "post_edit_validation" => 8 * 1024,
            "read_info" | "pagination" | "completeness" => 4 * 1024,
            _ => 1024,
        };
        if let Some(value) = payload.get(key)
            && let Some((value, size)) = preview_value(value, limit.min(remaining), 3)
        {
            fields.insert(key.to_owned(), value);
            remaining = remaining.saturating_sub(size + key.len() + 4);
        }
    }
    if shell {
        if !fields.contains_key("truncated")
            && let Some(truncated) = payload
                .pointer("/metadata/truncated")
                .and_then(|value| value.as_bool().or_else(|| value.as_str()?.parse().ok()))
        {
            fields.insert("truncated".into(), json!(truncated));
        }
        let metadata = ["workdir", "final_command"]
            .into_iter()
            .filter_map(|key| {
                let value = payload.get("metadata")?.get(key)?;
                Some((key.to_owned(), value.clone()))
            })
            .collect::<Map<_, _>>();
        if !metadata.is_empty() {
            fields.insert("metadata".into(), Value::Object(metadata));
        }
    }
    (!fields.is_empty()).then_some(Value::Object(fields))
}

pub(in crate::session) fn hosted_outcome_facts(
    details: &agena_domain::ToolOutput,
) -> Option<Value> {
    let facts = RESULT_FACTS
        .iter()
        .filter_map(|&key| {
            let field = details.payload.get(key)?;
            bounded_json::size(field, 2048).ok()?;
            Some((key.to_owned(), field.into()))
        })
        .collect::<Map<_, _>>();
    (!facts.is_empty()).then_some(Value::Object(facts))
}

/// Fit JSON by keeping whole nodes and bounding individual strings. The
/// result always has an independently parseable JSON representation.
fn preview_value(value: &Value, budget: usize, depth: u8) -> Option<(Value, usize)> {
    if let Ok(size) = bounded_json::size(value, budget) {
        return Some((value.clone(), size));
    }
    match value {
        Value::String(text) => {
            let bytes = budget.checked_sub(5)?;
            let end = agena_domain::text::json_escaped_prefix_end(text, bytes);
            let text = &text[..end];
            let length = agena_domain::text::json_escaped_len(text) + 5;
            Some((Value::String(format!("{text}...")), length))
        }
        Value::Array(items) if depth > 0 => {
            let mut size = 2;
            let mut selected = Vec::new();
            for item in items {
                let start = size + usize::from(!selected.is_empty());
                let Some((preview, count)) = budget
                    .checked_sub(start)
                    .and_then(|budget| preview_value(item, budget, depth - 1))
                else {
                    break;
                };
                size = start + count;
                selected.push(preview);
            }
            (size <= budget).then_some((Value::Array(selected), size))
        }
        Value::Object(fields) if depth > 0 => {
            let mut selected = Map::new();
            let mut size = 2;
            add_preview_fields(fields, &mut selected, &mut size, budget, depth - 1);
            (size <= budget).then_some((Value::Object(selected), size))
        }
        _ => None,
    }
}

fn add_preview_fields(
    fields: &Map<String, Value>,
    selected: &mut Map<String, Value>,
    size: &mut usize,
    limit: usize,
    depth: u8,
) {
    // Reserve space for pagination and outcome facts before considering data.
    let prioritized = RESULT_FACTS
        .iter()
        .filter_map(|key| fields.get_key_value(*key));
    let other = fields
        .iter()
        .filter(|(key, _)| !RESULT_FACTS.contains(&key.as_str()));
    for (key, value) in prioritized.chain(other) {
        if selected.contains_key(key) {
            continue;
        }
        let overhead =
            agena_domain::text::json_escaped_len(key) + 3 + usize::from(!selected.is_empty());
        if let Some(budget) = limit.checked_sub(*size + overhead)
            && let Some((preview, count)) = preview_value(value, budget, depth)
        {
            selected.insert(key.clone(), preview);
            *size += overhead + count;
        }
    }
}

fn compact_json_model(payload: &Value) -> Result<String> {
    let mut preview = match result_facts(payload, false) {
        Some(Value::Object(fields)) => fields,
        _ => Map::new(),
    };
    preview.insert("preview_limited".into(), json!(true));
    let mut size = bounded_json::size(&preview, MODEL_RESULT_BYTES)
        .map_err(|error| invalid(error.to_string()))?;
    match payload {
        Value::Object(fields) => {
            add_preview_fields(fields, &mut preview, &mut size, MODEL_RESULT_BYTES, 3)
        }
        _ => {
            if let Some((value, _)) = preview_value(payload, MODEL_RESULT_BYTES - size - 12, 3) {
                preview.insert("preview".into(), value);
            }
        }
    }
    bounded_json::encode(&preview, MODEL_RESULT_BYTES).map_err(|error| invalid(error.to_string()))
}

fn bounded_model(text: String) -> Result<(String, bool)> {
    let oversized = crate::tool::model_output_exceeds_boundary(&text, 2000, MODEL_RESULT_BYTES);
    if !oversized {
        return Ok((text, false));
    }
    if let Ok(value) = serde_json::from_str::<Value>(&text) {
        return Ok((compact_json_model(&value)?, true));
    }
    Ok((
        crate::tool::bounded_model_output_preview(
            &text,
            "[Tool result preview limited.]",
            2000,
            MODEL_RESULT_BYTES,
        ),
        true,
    ))
}

fn raw_model(raw: &RawOutput) -> Result<(String, bool)> {
    let Some(payload) = &raw.payload else {
        return Ok((String::new(), false));
    };
    if payload.is_string()
        || (payload.as_object().is_some_and(|fields| fields.len() == 1)
            && payload.get("text").is_some_and(Value::is_string))
    {
        return bounded_model(raw.text_content().to_owned());
    }
    match bounded_json::encode(payload, MODEL_RESULT_BYTES) {
        Ok(text) => Ok((text, false)),
        Err(_) => Ok((compact_json_model(payload)?, true)),
    }
}

pub(in crate::session) fn inline_ui_model(payload: &Value) -> Option<Value> {
    let reference = [
        payload.get("reference"),
        payload.pointer("/inline_ui_prepared/reference"),
    ]
    .into_iter()
    .flatten()
    .filter_map(Value::as_str)
    .find(|reference| agena_domain::inline_reference_tool_id(reference).is_some())?;
    let marker = format!("```inline-ui\n{reference}\n```");
    let embed = payload
        .get("embed")
        .and_then(Value::as_str)
        .filter(|embed| *embed == marker)
        .unwrap_or(&marker);
    Some(json!({
        "reference": reference,
        "embed": embed,
        "revision": payload.get("revision").and_then(Value::as_u64).unwrap_or(1),
        "phase": payload.get("phase").and_then(Value::as_str).unwrap_or("complete"),
        "message": "Insert the embed unchanged in the answer to display it. Update this reference for new facts.",
    }))
}

fn stored_result_continuation(entry: EntryId, content: Option<&ContentStreamView>) -> Value {
    let offset = content.map_or(0, |head| head.retained_start);
    json!({
        "content_id": content.map(|head| head.id),
        "tool": "agena.session.read",
        "input": {"entry_id": entry.get(), "direction": "around", "byte_offset": offset},
        "instruction": "Use tools_call with this tool and input to read the stored result. Continue with next_byte_offset until it is null.",
    })
}

fn shell_budget(tool: &PromptTool, result: &Value) -> usize {
    let stored = result
        .pointer("/invocation/input/fields")
        .and_then(Value::as_array)
        .and_then(|fields| {
            fields
                .iter()
                .find(|field| field["name"] == "max_output_bytes")
        })
        .and_then(|field| field.pointer("/value/value").and_then(Value::as_u64));
    let input = tool.call.input.get("input").unwrap_or(&tool.call.input);
    let requested = stored
        .or_else(|| input.get("max_output_bytes").and_then(Value::as_u64))
        .or_else(|| {
            let input: Value = serde_json::from_str(input.as_str()?).ok()?;
            input.get("max_output_bytes").and_then(Value::as_u64)
        });
    requested.map_or(SHELL_DEFAULT_BYTES, |bytes| {
        bytes.clamp(1024, SHELL_DEFAULT_BYTES as u64) as usize
    })
}

fn enforce_shell_budget(
    envelope: &mut Value,
    limit: usize,
    entry: EntryId,
    spill: Option<&ContentStreamView>,
) -> Result<()> {
    if bounded_json::size(envelope, limit).is_ok() || !envelope["result"]["model"].is_string() {
        return Ok(());
    }
    let model = std::mem::replace(&mut envelope["result"]["model"], json!(""));
    envelope["result"]["preview_limited"] = json!(true);
    envelope["result"]["continuation"] = stored_result_continuation(entry, spill);
    let base =
        bounded_json::size(envelope, usize::MAX).map_err(|error| invalid(error.to_string()))?;
    let available = limit.saturating_sub(base);
    let text = model.as_str().expect("shell model text");
    let preview = if let Ok(payload) = serde_json::from_str::<Value>(text) {
        let mut facts = Map::new();
        let mut used = 2;
        for key in [
            "exit_code",
            "status",
            "truncated",
            "has_more",
            "next_offset",
            "next_cursor",
            "output_resource",
            "completion_reason",
        ] {
            if let Some(value) = payload.get(key)
                && let Ok(encoded) =
                    bounded_json::encode(&json!({key:value}), available.saturating_sub(used))
            {
                let bytes = agena_domain::text::json_escaped_len(&encoded).saturating_sub(2)
                    + usize::from(!facts.is_empty());
                if used + bytes <= available {
                    facts.insert(key.to_owned(), value.clone());
                    used += bytes;
                }
            }
        }
        if let Some(output) = payload.get("output").and_then(Value::as_str) {
            // Account for the field syntax and both levels of JSON escaping.
            let bytes = available.saturating_sub(used + 16) / 2;
            let end = agena_domain::text::json_escaped_prefix_end(output, bytes);
            if end > 0 {
                facts.insert("output".into(), json!(&output[..end]));
            }
        }
        bounded_json::encode(&facts, available.max(2))
            .map_err(|error| invalid(error.to_string()))?
    } else {
        text[..agena_domain::text::json_escaped_prefix_end(text, available)].to_owned()
    };
    envelope["result"]["model"] = Value::String(preview);
    Ok(())
}

pub(super) fn hosted_outcome(entry_id: EntryId, tool: &PromptTool) -> CompletionInputPart {
    let result = tool.result.as_ref().unwrap_or(&Value::Null);
    let field = |key| {
        result
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| !value.trim().is_empty())
    };
    let summary = field("summary").or_else(|| field("title"));
    let output = field("output_text").filter(|output| Some(*output) != summary);
    let short = |text: &str, limit| {
        agena_domain::text::truncate_utf8_with_marker(
            text,
            limit,
            "…",
            agena_domain::text::MarkerPlacement::AfterContent,
        )
        .text
    };
    let mut historical = json!({"provider_tool": tool.call.name, "phase": tool.phase});
    if let Some(summary) = summary {
        historical["summary"] = json!(short(summary, 1024));
    }
    if let Some(output) = output {
        historical["output"] = json!(short(output, 4096));
        if output.len() > 4096 {
            historical["continuation"] = stored_result_continuation(entry_id, None);
        }
    }
    if let Some(facts) = result.get("outcome_facts") {
        historical["facts"] = facts.clone();
    }
    if let Some(failure) = crate::error::replay_tool_failure(result, tool.phase) {
        historical["failure"] = failure;
    }
    CompletionInputPart::Text {
        text: format!("[Historical provider tool outcome]\n{historical}"),
    }
}

pub(in crate::session) struct Projection<'a> {
    pub reader: &'a KernelReader,
    pub session: SessionId,
    pub target: (&'a agena_domain::ModelRef, Option<&'a str>),
    pub executor: Option<&'a crate::tool::ToolExecutor>,
    pub budget: &'a ReadBudget,
}

pub(in crate::session) struct ProjectedTool {
    pub json: Value,
    pub attachments: Vec<CompletionInputAttachment>,
    pub media_leases: Vec<agena_storage::kernel::ReadLease>,
    pub media_modeled: usize,
}

pub(in crate::session) fn model_invocation(
    result: &Value,
    call: &ToolStart,
) -> Result<Option<ToolInvocation>> {
    Ok(result
        .get("invocation")
        .map(ToolInvocation::deserialize)
        .transpose()
        .map_err(|error| invalid(format!("invalid execution invocation: {error}")))?
        .or_else(|| legacy_invocation(call)))
}

pub(in crate::session) fn shell_result(result: &Value, call: &ToolStart) -> bool {
    let name = result_name(result, call);
    is_shell_exec(name)
        || (name == "exec"
            && result
                .pointer("/invocation/plugin_name")
                .and_then(Value::as_str)
                == Some("agena.shell"))
}

fn result_name<'a>(result: &'a Value, call: &'a ToolStart) -> &'a str {
    result
        .pointer("/invocation/name")
        .and_then(Value::as_str)
        .or_else(|| call.input.get("tool").and_then(Value::as_str))
        .unwrap_or(&call.name)
}

pub(in crate::session) async fn model_raw_output(
    reader: &KernelReader,
    session: SessionId,
    stored: &Value,
    spill: Option<&ContentStreamView>,
    shell: bool,
) -> Result<(RawOutput, bool)> {
    let mut raw = RawOutput::deserialize(stored)
        .map_err(|error| invalid(format!("invalid raw tool output: {error}")))?;
    let restored = match spill.filter(|head| complete_preview(head)) {
        Some(head) => match read_preview(reader, session, head).await {
            Ok(text) => serde_json::from_str::<Value>(&text).ok(),
            Err(error) => {
                tracing::warn!(%error, content_id = %head.id, "spilled tool result could not be hydrated");
                None
            }
        },
        None => None,
    };
    let spill_omitted = raw.fields.iter().any(root_json_field) && restored.is_none();
    raw.payload = restored.or(raw.payload);
    if raw.payload.is_none() {
        if stored.get("payload") == Some(&Value::Null) {
            raw.payload = Some(Value::Null);
        } else if spill_omitted {
            raw.payload = Some(json!({"preview_limited": true}));
        }
    }
    if shell
        && let Some(Value::Object(payload)) = raw.payload.as_mut()
        && !payload.contains_key("truncated")
        && let Some(truncated) = payload
            .get_mut("metadata")
            .and_then(Value::as_object_mut)
            .and_then(|metadata| metadata.remove("truncated"))
            .and_then(|truncated| {
                truncated
                    .as_bool()
                    .or_else(|| truncated.as_str()?.parse().ok())
            })
    {
        payload.insert("truncated".into(), json!(truncated));
    }
    Ok((raw, spill_omitted))
}

pub(in crate::session) fn external_message(
    mut result: Value,
    notices: Vec<String>,
    summary: Option<&str>,
) -> Result<String> {
    let has_sources = result["sources"]
        .as_array()
        .is_some_and(|sources| !sources.is_empty());
    if notices.is_empty() && !has_sources && result["result"]["continuation"].is_null() {
        if let Some(text) = result["result"]["model"]
            .as_str()
            .or_else(|| result.as_str())
        {
            return Ok(if text.is_empty() {
                summary.unwrap_or("Tool completed.")
            } else {
                text
            }
            .to_owned());
        }
        return bounded_json::encode(&result, MODEL_RESULT_BYTES)
            .map_err(|error| invalid(error.to_string()));
    }
    if !notices.is_empty() {
        result["attachment_notices"] = json!(notices);
    }
    if let Some(model) = result["result"]["model"]
        .as_str()
        .and_then(|text| serde_json::from_str::<Value>(text).ok())
    {
        result["result"]["model"] = model;
    }
    match bounded_json::encode(&result, MODEL_RESULT_BYTES) {
        Ok(text) => Ok(text),
        Err(_) => compact_json_model(&result),
    }
}

impl Projection<'_> {
    pub async fn result(
        &self,
        entry_id: EntryId,
        tool: &PromptTool,
        heads: &[&ContentStreamView],
    ) -> Result<ProjectedTool> {
        let mut projected = ProjectedTool {
            json: json!({"phase": tool.phase, "result": null, "sources": []}),
            attachments: Vec::new(),
            media_leases: Vec::new(),
            media_modeled: 0,
        };
        let result = tool.result.as_ref().unwrap_or(&Value::Null);
        let name = result_name(result, &tool.call);
        let shell = shell_result(result, &tool.call);
        let mut spill = None;
        let mut hidden_sources = Vec::new();
        let failure = crate::error::replay_tool_failure(result, tool.phase);
        if let Some(response) = result.get("tool_api_response") {
            let (text, source) = self.protocol_text(response, result, heads).await?;
            if let Some(failure) = failure {
                let mut model = json!({"failure": failure});
                if !text.is_empty() {
                    model["tool_api_response"] = json!({"output_text": text});
                } else if let Some(source) = source {
                    model["continuation"] = stored_result_continuation(entry_id, Some(source));
                }
                projected.json["result"] = model;
            } else {
                // Successful protocol output always uses the same JSON string.
                projected.json = Value::String(if text.is_empty() && source.is_some() {
                    let continuation = stored_result_continuation(entry_id, source);
                    format!(
                        "The saved tool response exceeds the model delivery limit or its capture is incomplete. {} {continuation}",
                        continuation["instruction"].as_str().unwrap_or_default()
                    )
                } else {
                    text
                });
            }
            return Ok(projected);
        }
        if let Some(failure) = failure {
            projected.json["result"] = json!({"failure": failure});
        } else if let Some(stored) = result.get("raw_output") {
            let fields = stored
                .get("fields")
                .map(Vec::<ContentField>::deserialize)
                .transpose()
                .map_err(|error| invalid(error.to_string()))?
                .unwrap_or_default();
            hidden_sources.extend(fields.iter().map(|field| field.resource.resource_id));
            let root = fields.iter().find(|field| root_json_field(field));
            spill = root.and_then(|field| {
                heads
                    .iter()
                    .copied()
                    .find(|head| head.id == field.resource.resource_id)
            });

            let payload = stored.get("payload");
            let inline_ui = agena_domain::is_inline_ui_prepare_tool(name);
            let receipt = inline_ui
                .then(|| payload.and_then(inline_ui_model))
                .flatten();
            let (text, limited) = if let Some(receipt) = receipt {
                (receipt.to_string(), false)
            } else {
                let (mut raw, spill_omitted) =
                    model_raw_output(self.reader, self.session, stored, spill, shell).await?;
                self.attachments(
                    result,
                    entry_id,
                    std::mem::take(&mut raw.attachments),
                    &mut projected,
                )
                .await?;
                if inline_ui {
                    let receipt = raw.payload.as_ref().and_then(inline_ui_model);
                    (
                        receipt.map_or_else(
                            || "The saved inline UI receipt is unavailable.".into(),
                            |receipt| receipt.to_string(),
                        ),
                        false,
                    )
                } else {
                    let plugin_model = if let Some(executor) = self.executor
                        && let Some(invocation) = model_invocation(result, &tool.call)?
                    {
                        match executor.render_plugin_tool_result(&invocation, &raw).await {
                            Ok(rendered) => rendered.and_then(|rendered| rendered.model),
                            Err(error) => {
                                tracing::warn!(%error, tool = %name, "plugin tool renderer failed");
                                None
                            }
                        }
                    } else {
                        None
                    };
                    if let Some(text) = plugin_model {
                        // Continuation offsets refer to the renderer's text.
                        spill = None;
                        bounded_model(text)?
                    } else {
                        let (text, limited) = raw_model(&raw)?;
                        (text, limited || spill_omitted)
                    }
                }
            };
            projected.json["result"] = json!({"model": text});
            if limited {
                projected.json["result"]["preview_limited"] = json!(true);
                projected.json["result"]["continuation"] =
                    stored_result_continuation(entry_id, spill);
            }
        } else {
            projected.json["result"] = match bounded_json::size(result, MODEL_RESULT_BYTES) {
                Ok(_) => result.clone(),
                Err(_) => json!({"model": compact_json_model(result)?, "preview_limited":true,
                    "continuation":stored_result_continuation(entry_id, None)}),
            };
        }

        let mut sources = Vec::new();
        for head in heads {
            if shell && head.kind == ContentKind::Log {
                sources.push(json!({
                    "content_id": head.id, "kind": head.kind, "capture_state": head.state,
                    "continuation": "Transcript capture. Use the saved result continuation for the hook-processed output when available.",
                }));
            } else if hidden_sources.contains(&head.id)
                || (head.kind == ContentKind::Text && result.get("capture_error").is_some())
            {
                // The stored payload is either already projected or linked above.
            } else {
                let mut source = tool_content(self.reader, self.session, head).await?;
                if head.kind == ContentKind::Text
                    && source["body"]["preview_limited"] == true
                    && result.get("raw_output").is_none()
                    && heads.len() == 1
                {
                    source["continuation"] = stored_result_continuation(entry_id, Some(head));
                }
                sources.push(source);
            }
        }
        projected.json["sources"] = Value::Array(sources);
        if shell {
            enforce_shell_budget(
                &mut projected.json,
                shell_budget(tool, result),
                entry_id,
                spill,
            )?;
        }
        Ok(projected)
    }

    async fn protocol_text<'h>(
        &self,
        response: &Value,
        result: &Value,
        heads: &[&'h ContentStreamView],
    ) -> Result<(String, Option<&'h ContentStreamView>)> {
        if let Some(text) = response.get("output_text").and_then(Value::as_str)
            && !text.is_empty()
        {
            return Ok((text.to_owned(), None));
        }
        let head = protocol_source(result, heads);
        match head {
            Some(head) if complete_preview(head) => Ok((
                read_preview(self.reader, self.session, head).await?,
                Some(head),
            )),
            _ => Ok((String::new(), head)),
        }
    }

    async fn attachments(
        &self,
        result: &Value,
        entry: EntryId,
        items: Vec<agena_domain::AttachmentItem>,
        projected: &mut ProjectedTool,
    ) -> Result<()> {
        let file_route = result
            .get("attachment_route")
            .and_then(|binding| media::AttachmentRoute::deserialize(binding).ok());
        for item in items {
            if let Some(hydrated) = media::hydrate_attachment(
                self.reader,
                self.session,
                entry,
                &item,
                self.target,
                file_route.as_ref(),
                self.budget,
            )
            .await?
            {
                if let Some(lease) = hydrated.lease {
                    projected.media_modeled =
                        projected.media_modeled.saturating_add(hydrated.modeled);
                    projected.media_leases.push(lease);
                }
                projected.attachments.push(hydrated.attachment);
            } else {
                projected
                    .attachments
                    .push(media::completion_attachment(&item));
            }
        }
        Ok(())
    }
}

async fn read_preview(
    reader: &KernelReader,
    session: SessionId,
    head: &ContentStreamView,
) -> Result<String> {
    let mut allowance = TOOL_PREVIEW_BYTES * 2 + 512;
    read_text(reader, session, head, &mut allowance, None).await
}

pub(in crate::session) fn complete_preview(head: &ContentStreamView) -> bool {
    preview_fits(head)
        && head.state == agena_storage::kernel::CaptureState::Complete
        && head.capture_error.is_none()
        && head.capture_loss.committed_packets == 0
}

fn preview_fits(head: &ContentStreamView) -> bool {
    head.kind == ContentKind::Text
        && head.committed > 0
        && head.retained_start == 0
        && head.committed <= TOOL_PREVIEW_BYTES as u64
}

pub(in crate::session) fn protocol_source<'a>(
    result: &Value,
    heads: &[&'a ContentStreamView],
) -> Option<&'a ContentStreamView> {
    let content = result
        .get("tool_api_content")
        .and_then(|value| agena_domain::ContentId::deserialize(value).ok());
    heads
        .iter()
        .copied()
        .find(|head| head.kind == ContentKind::Text && content.is_none_or(|id| head.id == id))
}

fn legacy_invocation(call: &ToolStart) -> Option<ToolInvocation> {
    let function = agena_domain::ToolApiFunction::from_function_name(&call.name);
    let arguments = agena_domain::StructuredObject::try_from(call.input.clone()).ok()?;
    match function {
        Some(agena_domain::ToolApiFunction::Call) => {
            let call = agena_domain::ToolApiCall {
                function: agena_domain::ToolApiFunction::Call,
                arguments,
            };
            match agena_tool_api::ToolApiCatalog::default()
                .dispatch(&call)
                .ok()?
            {
                agena_tool_api::ToolApiAction::Execute(request) => {
                    Some(ToolInvocation::new(request.tool, request.input))
                }
                _ => None,
            }
        }
        None => Some(ToolInvocation::new(call.name.clone(), arguments)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inline_ui_model_uses_receipt_fields_from_both_saved_shapes() {
        let reference = "ui_3_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let embed = format!("```inline-ui\n{reference}\n```");
        let legacy =
            json!({"inline_ui_prepared":{"reference":reference,"document":"private".repeat(8192)}});
        let wave_one = json!({"reference":reference,"embed":embed,"revision":4,"phase":"loading",
            "inline_ui_prepared":{"reference":reference,"document":"private".repeat(8192)}});
        for (payload, revision, phase) in [(legacy, 1, "complete"), (wave_one, 4, "loading")] {
            let projected = inline_ui_model(&payload).unwrap();
            assert_eq!(projected["reference"], reference);
            assert_eq!(projected["embed"], embed);
            assert_eq!(projected["revision"], revision);
            assert_eq!(projected["phase"], phase);
            assert!(projected.get("inline_ui_prepared").is_none());
            assert!(!projected.to_string().contains("private"));
        }
    }
}
