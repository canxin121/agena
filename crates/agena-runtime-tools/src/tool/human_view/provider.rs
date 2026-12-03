use agena_domain::ViewBlock;
use serde_json::{Map, Value};

use super::BuiltinHumanRenderer;

impl BuiltinHumanRenderer {
    pub(super) fn provider_operation_label(tool_name: &str) -> &'static str {
        agena_tool::provider_tools::cloud_tool(tool_name)
            .map(|tool| tool.title)
            .unwrap_or("Provider operation")
    }

    fn provider_call_value(call: &Map<String, Value>, keys: &[&str]) -> String {
        keys.iter()
            .find_map(|key| call.get(*key))
            .and_then(|value| match value {
                Value::String(value) => (!value.trim().is_empty()).then(|| value.trim().to_owned()),
                Value::Number(value) => Some(value.to_string()),
                Value::Bool(value) => Some(value.to_string()),
                Value::Object(object) => object
                    .get("name")
                    .or_else(|| object.get("type"))
                    .or_else(|| object.get("command"))
                    .or_else(|| object.get("query"))
                    .map(Self::generic_field_value),
                _ => None,
            })
            .unwrap_or_default()
    }

    fn provider_call_action(call: &Map<String, Value>) -> String {
        if let Some(action) = call.get("action") {
            match action {
                Value::Object(action) => {
                    for key in ["type", "name", "action", "command", "query"] {
                        if let Some(value) = action.get(key).and_then(Value::as_str)
                            && !value.trim().is_empty()
                        {
                            return value.trim().to_owned();
                        }
                    }
                }
                Value::String(action) if !action.trim().is_empty() => {
                    return action.trim().to_owned();
                }
                _ => {}
            }
        }
        Self::provider_call_value(call, &["name", "tool", "command", "query", "type"])
    }

    fn provider_call_target(call: &Map<String, Value>) -> String {
        for container_key in ["action", "operation", "input"] {
            let Some(value) = call.get(container_key) else {
                continue;
            };
            if let Some(object) = value.as_object() {
                for key in [
                    "path",
                    "command",
                    "commands",
                    "name",
                    "server_label",
                    "server",
                    "query",
                    "target",
                ] {
                    if let Some(value) = object.get(key) {
                        let rendered = Self::generic_field_value(value);
                        if !rendered.trim().is_empty() {
                            return rendered;
                        }
                    }
                }
            } else {
                let rendered = Self::generic_field_value(value);
                if !rendered.trim().is_empty() {
                    return rendered;
                }
            }
        }
        Self::provider_call_value(
            call,
            &[
                "path",
                "command",
                "name",
                "tool",
                "server_label",
                "server",
                "query",
            ],
        )
    }

    fn provider_call_operation_label(tool_name: &str) -> &'static str {
        if tool_name == "chatgpt.shell" {
            "Shell call"
        } else {
            "Tool call"
        }
    }

    fn provider_call_operation_blocks(key: &str, calls: &[Value]) -> Vec<ViewBlock> {
        calls
            .iter()
            .take(Self::MAX_DOCUMENT_BLOCKS / 2)
            .enumerate()
            .filter_map(|(index, call)| {
                let call = call.as_object()?;
                let target = Self::provider_call_target(call);
                let action = Self::provider_call_action(call);
                let fields = [
                    (
                        "Action",
                        if action == target {
                            String::new()
                        } else {
                            action
                        },
                    ),
                    (
                        "ID",
                        Self::provider_call_value(call, &["id", "call_id", "callId"]),
                    ),
                    (
                        "Status",
                        Self::provider_call_value(call, &["status", "state"]),
                    ),
                    ("Target", target),
                    (
                        "Server",
                        Self::provider_call_value(call, &["server", "server_name"]),
                    ),
                ];
                Self::details_block_if_nonempty(
                    format!("provider-call-operation-{index}"),
                    Self::provider_call_operation_label(key),
                    &fields,
                )
            })
            .collect()
    }

    fn provider_count_value(object: &Map<String, Value>, keys: &[&str]) -> String {
        keys.iter()
            .find_map(|key| object.get(*key))
            .and_then(|value| {
                value
                    .as_array()
                    .map(|values| values.len().to_string())
                    .or_else(|| value.as_u64().map(|value| value.to_string()))
            })
            .unwrap_or_default()
    }

    fn provider_content_blocks(id: &str, title: &str, value: &Value) -> Vec<ViewBlock> {
        let values = value
            .as_array()
            .map_or_else(|| std::slice::from_ref(value), Vec::as_slice);
        let mut body = String::new();
        let mut structured = Vec::new();
        for (index, value) in values
            .iter()
            .take(Self::MAX_DOCUMENT_BLOCKS / 2)
            .enumerate()
        {
            let text = value
                .as_str()
                .or_else(|| {
                    ["text", "content", "markdown"]
                        .iter()
                        .find_map(|key| value.get(*key).and_then(Value::as_str))
                })
                .filter(|text| !text.trim().is_empty());
            if let Some(text) = text {
                if !body.is_empty() {
                    body.push_str("\n\n");
                }
                body.push_str(&Self::bounded_markdown(&Self::redacted_display_text(text)));
                if body.len() > Self::MAX_DOCUMENT_BYTES / 2 {
                    body.push_str("\n\n_Additional provider content omitted._");
                    break;
                }
            } else {
                structured.extend(Self::generic_value_blocks(
                    &format!("{id}-data-{index}"),
                    "Other content",
                    value,
                ));
            }
        }
        let mut blocks = Vec::new();
        if !body.is_empty() {
            blocks.push(Self::markdown_block(
                id,
                format!(
                    "### {}\n{}",
                    Self::heading_text(title),
                    Self::bounded_markdown(&body)
                ),
            ));
        }
        blocks.extend(structured);
        blocks.extend(Self::omitted_rows(
            id,
            values.len(),
            Self::MAX_DOCUMENT_BLOCKS / 2,
        ));
        blocks
    }

    fn provider_has_pending_calls(object: &Map<String, Value>) -> bool {
        object
            .get("pending_calls")
            .and_then(Value::as_array)
            .is_some_and(|calls| !calls.is_empty())
            || object.get("continuation_required").and_then(Value::as_bool) == Some(true)
    }

    fn specific_provider_operation_blocks(
        key: &str,
        object: &Map<String, Value>,
    ) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        match key {
            "chatgpt.realtime" | "gemini.realtime" => {
                if let Some(transcript) = object.get("transcript").and_then(Value::as_str) {
                    blocks.push(Self::markdown_block(
                        "provider-transcript",
                        Self::bounded_human_text(transcript),
                    ));
                }
            }
            "chatgpt.file_search" | "gemini.file_search" => {
                let fields = [
                    ("Query", Self::object_text(object, "query")),
                    ("Store", Self::object_text(object, "vector_store_id")),
                    ("Stores", Self::object_text(object, "vector_store_ids")),
                    (
                        "Hits",
                        Self::provider_count_value(
                            object,
                            &[
                                "file_results",
                                "file_search_results",
                                "files",
                                "documents",
                                "matches",
                                "results",
                                "file_count",
                                "retrieved_count",
                            ],
                        ),
                    ),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("provider-file-search", "File search", &fields)
                {
                    blocks.push(block);
                }
                for (child_key, title) in [
                    ("file_results", "File results"),
                    ("file_search_results", "File results"),
                    ("files", "Files"),
                    ("documents", "Documents"),
                    ("matches", "Matches"),
                    ("results", "Results"),
                ] {
                    if let Some(values) = Self::object_array(object, child_key) {
                        if let Some(table) = Self::scalar_table(
                            format!("provider-file-{child_key}"),
                            title,
                            values,
                            &[
                                ("name", "Name"),
                                ("file_name", "File"),
                                ("title", "Title"),
                                ("path", "Path"),
                                ("score", "Score"),
                                ("snippet", "Snippet"),
                            ],
                        ) {
                            blocks.push(table);
                        } else if values.is_empty() {
                            blocks.push(Self::markdown_block(
                                format!("provider-file-{child_key}"),
                                format!("### {title}\nNo file hits returned."),
                            ));
                        }
                        break;
                    }
                }
                if !blocks.iter().any(|block| {
                    matches!(
                        block.block_id(),
                        Some(
                            "provider-file-file_results"
                                | "provider-file-file_search_results"
                                | "provider-file-files"
                                | "provider-file-documents"
                                | "provider-file-matches"
                                | "provider-file-results"
                        )
                    )
                }) && !Self::provider_has_pending_calls(object)
                {
                    blocks.push(Self::markdown_block(
                        "provider-file-results",
                        "### File results\nNo file hits returned.",
                    ));
                }
            }
            "gemini.google_maps" => {
                let fields = [
                    ("Query", Self::object_text(object, "query")),
                    (
                        "Places",
                        Self::provider_count_value(
                            object,
                            &[
                                "places",
                                "map_results",
                                "locations",
                                "results",
                                "place_count",
                                "result_count",
                            ],
                        ),
                    ),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("provider-maps", "Map search", &fields)
                {
                    blocks.push(block);
                }
                for child_key in ["places", "map_results", "locations", "results"] {
                    if let Some(values) = Self::object_array(object, child_key) {
                        if let Some(table) = Self::scalar_table(
                            "provider-places",
                            "Places",
                            values,
                            &[
                                ("name", "Name"),
                                ("address", "Address"),
                                ("rating", "Rating"),
                                ("url", "URL"),
                                ("distance", "Distance"),
                            ],
                        ) {
                            blocks.push(table);
                        } else if values.is_empty() {
                            blocks.push(Self::markdown_block(
                                "provider-places",
                                "### Places\nNo places found.",
                            ));
                        }
                        break;
                    }
                }
                if blocks
                    .iter()
                    .all(|block| block.block_id() != Some("provider-places"))
                    && !Self::provider_has_pending_calls(object)
                {
                    blocks.push(Self::markdown_block(
                        "provider-places",
                        "### Places\nNo places found.",
                    ));
                }
            }
            "gemini.url_context" | "claude.web_fetch" => {
                let fields = [
                    ("URL", Self::object_text(object, "url")),
                    (
                        "Fetched",
                        Self::provider_count_value(
                            object,
                            &[
                                "fetched_urls",
                                "loaded_urls",
                                "pages",
                                "documents",
                                "urls",
                                "fetched_count",
                                "loaded_count",
                                "page_count",
                            ],
                        ),
                    ),
                    ("HTTP status", Self::object_text(object, "status")),
                ];
                if let Some(block) = Self::details_block_if_nonempty(
                    "provider-web-fetch",
                    "Fetched context",
                    &fields,
                ) {
                    blocks.push(block);
                }
                if Self::provider_count_value(
                    object,
                    &[
                        "fetched_urls",
                        "loaded_urls",
                        "pages",
                        "documents",
                        "urls",
                        "fetched_count",
                        "loaded_count",
                        "page_count",
                    ],
                )
                .is_empty()
                    && !Self::provider_has_pending_calls(object)
                {
                    blocks.push(Self::markdown_block(
                        "provider-web-fetch-empty",
                        "### Fetched context\nNo URLs were fetched.",
                    ));
                }
            }
            "chatgpt.code_interpreter" | "claude.code_execution" | "gemini.code_execution" => {
                let fields = [
                    ("Status", Self::object_text(object, "status")),
                    ("Exit code", Self::object_text(object, "exit_code")),
                    ("Outcome", Self::object_text(object, "outcome")),
                    (
                        "Outputs",
                        Self::provider_count_value(object, &["outputs", "results", "output_count"]),
                    ),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("provider-code", "Code execution", &fields)
                {
                    blocks.push(block);
                }
                if let Some(output) = object.get("outputs").or_else(|| object.get("results")) {
                    blocks.extend(Self::provider_content_blocks(
                        "provider-code-output",
                        "Execution output",
                        output,
                    ));
                }
            }
            "chatgpt.shell" => {
                let pending_command = Self::object_array(object, "pending_calls")
                    .and_then(|calls| calls.first())
                    .and_then(Value::as_object)
                    .map(Self::provider_call_target)
                    .unwrap_or_default();
                let command = Self::object_text(object, "command");
                let outcome = Self::object_text(object, "outcome");
                let status = if !outcome.is_empty() && outcome != "completed" {
                    outcome.replace('_', " ")
                } else {
                    Self::object_text(object, "status")
                };
                let fields = [
                    (
                        "Command",
                        if command == pending_command {
                            String::new()
                        } else {
                            command
                        },
                    ),
                    ("Status", status),
                    ("Exit code", Self::object_text(object, "exit_code")),
                ];
                blocks.extend(Self::details_block_if_nonempty(
                    "provider-shell",
                    "Shell result",
                    &fields,
                ));
                for (field, label) in [
                    ("output", "Output"),
                    ("stdout", "Standard output"),
                    ("stderr", "Standard error"),
                ] {
                    if let Some(text) = object
                        .get(field)
                        .and_then(Value::as_str)
                        .filter(|text| !text.trim().is_empty())
                    {
                        if field == "output" && object.get("stdout") == object.get("output") {
                            continue;
                        }
                        blocks.push(Self::markdown_code_block(
                            format!("provider-shell-{field}"),
                            label,
                            text,
                            Some("text"),
                        ));
                    } else if let Some(value) = object
                        .get(field)
                        .filter(|value| value.is_object() || value.is_array())
                    {
                        blocks.extend(Self::provider_content_blocks(
                            &format!("provider-shell-{field}"),
                            label,
                            value,
                        ));
                    }
                }
            }
            "chatgpt.image_generate"
            | "chatgpt.responses_image_generation"
            | "chatgpt.image_edit"
            | "gemini.image_generation"
            | "gemini.image_edit" => {
                let fields = [
                    ("Path", Self::object_text(object, "path")),
                    ("MIME", Self::object_text(object, "mime")),
                    (
                        "Images",
                        Self::provider_count_value(object, &["images", "outputs", "image_count"]),
                    ),
                    ("Size", Self::object_text(object, "size_bytes")),
                    ("SHA-256", Self::object_text(object, "sha256")),
                    ("Prompt", Self::object_text(object, "revised_prompt")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("provider-image", "Image result", &fields)
                {
                    blocks.push(block);
                }
            }
            _ => {}
        }
        blocks
    }

    pub(super) fn specific_provider_blocks(
        tool_name: &str,
        object: &Map<String, Value>,
        plain_text: &str,
    ) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        let cloud = agena_tool::provider_tools::cloud_tool(tool_name);
        let cloud_operation = cloud.map(|tool| tool.operation);
        let operation_label = Self::provider_operation_label(tool_name);
        let tool_name = agena_tool::provider_tools::canonical_cloud_identity(tool_name);
        let operation_blocks = Self::specific_provider_operation_blocks(tool_name, object);
        let operation_has_status = operation_blocks.iter().any(|block| {
            block.text_value().is_some_and(|text| {
                text.contains("**Status**:") || text.contains("**HTTP status**:")
            })
        });
        let mut fields = Vec::new();
        for (key, label) in [
            ("operation", "Operation"),
            ("provider", "Provider"),
            ("status", "Status"),
            ("model", "Model"),
            ("continuation_required", "Continuation required"),
        ] {
            if (key == "provider" && cloud.is_some()) || (key == "status" && operation_has_status) {
                continue;
            }
            let value = Self::object_text(object, key);
            if !value.is_empty() && !(key == "continuation_required" && value == "false") {
                fields.push((label, value));
            }
        }

        let provider_status = Self::object_text(object, "provider_status");
        if !provider_status.is_empty() && provider_status != Self::object_text(object, "status") {
            fields.push(("Provider status", provider_status));
        }
        let resource_id = Self::object_text(object, "resource_id");
        if !resource_id.is_empty() {
            fields.push(("Resource ID", resource_id));
        }
        let receipt_path = object
            .get("receipt_path")
            .and_then(Value::as_str)
            .or_else(|| {
                object
                    .get("response_receipt")
                    .and_then(|receipt| receipt.get("path"))
                    .and_then(Value::as_str)
            });
        if let Some(path) = receipt_path.filter(|path| !path.trim().is_empty()) {
            fields.push(("Receipt path", Self::bounded_generic_text(path)));
        }
        let outcome = Self::object_text(object, "outcome");
        if !outcome.is_empty()
            && outcome != "completed"
            && outcome != Self::object_text(object, "status")
            && !(tool_name == "chatgpt.shell" && operation_has_status)
        {
            fields.push(("Outcome", outcome.replace('_', " ")));
        }
        if object.get("pending") == Some(&Value::Bool(true)) {
            fields.push(("Pending", "yes".to_owned()));
        }
        if object
            .get("response")
            .is_some_and(|value| value.get("truncated") == Some(&Value::Bool(true)))
        {
            fields.push(("Receipt preview", "truncated".to_owned()));
        }

        if !fields.is_empty() || cloud.is_some() {
            blocks.push(Self::details_block(
                "provider-meta",
                operation_label,
                &fields,
            ));
        }
        if matches!(
            cloud_operation,
            Some("image_understanding" | "document_understanding")
        ) {
            if let Some(inputs) = Self::object_array(object, "media_inputs")
                && let Some(table) = Self::scalar_table(
                    "provider-media-inputs",
                    "Analyzed inputs",
                    inputs,
                    &[
                        ("filename", "File"),
                        ("mime", "Media type"),
                        ("size_bytes", "Bytes"),
                        ("transport", "Transport"),
                        ("sha256", "SHA-256"),
                    ],
                )
            {
                blocks.push(table);
            }
            if let Some(details) = Self::details_block_if_nonempty(
                "provider-media-delivery",
                "Media delivery",
                &[
                    ("Input sent", Self::object_text(object, "input_sent")),
                    (
                        "Remote file created by analysis",
                        Self::object_text(object, "remote_file_created_by_analysis"),
                    ),
                    ("Outcome", Self::object_text(object, "outcome")),
                ],
            ) {
                blocks.push(details);
            }
            if let Some(text) = Some(plain_text).filter(|value| !value.trim().is_empty()) {
                blocks.push(Self::markdown_block(
                    "provider-media-analysis",
                    format!("### Analysis\n{}", Self::bounded_markdown(text)),
                ));
            }
        }
        if matches!(
            cloud_operation,
            Some("file_upload" | "file_status" | "file_delete")
        ) && let Some(details) = Self::details_block_if_nonempty(
            "provider-media-lifecycle",
            "Cloud file lifecycle",
            &[
                ("Owned handle", Self::object_text(object, "handle")),
                ("State", Self::object_text(object, "state")),
                ("File", Self::object_text(object, "filename")),
                ("Media type", Self::object_text(object, "mime")),
                ("Bytes", Self::object_text(object, "size_bytes")),
                ("SHA-256", Self::object_text(object, "sha256")),
                ("Provider file", Self::object_text(object, "remote_file_id")),
                ("Expires at", Self::object_text(object, "expires_at")),
                (
                    "Deletion acknowledged",
                    Self::object_text(object, "deletion_acknowledged"),
                ),
                (
                    "Physical erasure guaranteed",
                    Self::object_text(object, "physical_erasure_guaranteed"),
                ),
                ("Warning", Self::object_text(object, "warning")),
            ],
        ) {
            blocks.push(details);
        }
        blocks.extend(operation_blocks);
        if let Some(calls) = Self::object_array(object, "pending_calls") {
            let calls_rendered = Self::provider_call_operation_blocks(tool_name, calls);
            if !calls_rendered.is_empty() {
                blocks.extend(calls_rendered);
                blocks.extend(Self::omitted_rows(
                    "provider-calls",
                    calls.len(),
                    Self::MAX_DOCUMENT_BLOCKS / 2,
                ));
            } else if object.get("continuation_required").and_then(Value::as_bool) == Some(true) {
                blocks.push(Self::markdown_block(
                    "provider-calls",
                    if cloud.is_some() {"### Cloud continuation\nThe vendor-hosted operation may require continuation. No local command or client tool callback is requested."} else {"### Pending calls\nNo pending calls could be decoded."},
                ));
            }
        }
        if let Some(sources) = Self::object_array(object, "sources") {
            let source_title = match tool_name {
                "gemini.google_maps" => "Places",
                "gemini.url_context" | "claude.web_fetch" => "Fetched sources",
                "chatgpt.file_search" | "gemini.file_search" => "File citations",
                _ => "Sources",
            };
            if !sources.is_empty()
                && let Some(table) = Self::scalar_table(
                    "provider-sources",
                    source_title,
                    sources,
                    &[
                        ("title", "Title"),
                        ("url", "URL"),
                        ("domain", "Domain"),
                        ("snippet", "Snippet"),
                    ],
                )
            {
                blocks.push(table);
            } else if tool_name.contains("web_search")
                || tool_name.contains("web_fetch")
                || tool_name.ends_with(".google_search")
            {
                blocks.push(Self::markdown_block(
                    "provider-sources",
                    "### Sources\nNo sources returned.",
                ));
            }
        }
        if let Some(usage) = object.get("usage") {
            blocks.extend(Self::generic_value_blocks("provider-usage", "Usage", usage));
        }
        if let Some(content) = object.get("assistant_content") {
            blocks.extend(Self::provider_content_blocks(
                "provider-content",
                "Assistant response",
                content,
            ));
        }
        let receipt_error = agena_tool::provider_tools::receipt_error(object);
        if let Some(error) = receipt_error {
            blocks.extend(Self::generic_value_blocks(
                "provider-error",
                if tool_name == "claude.advisor" {
                    "Advisor error"
                } else {
                    "Provider error"
                },
                error,
            ));
        }
        if let Some(warnings) = Self::object_array(object, "persistence_warnings")
            .filter(|warnings| !warnings.is_empty())
        {
            blocks.push(Self::string_list_block(
                "provider-receipt-warnings",
                "Receipt warnings",
                Some(warnings),
                "",
            ));
        }
        if let Some(response) = agena_tool::provider_tools::vendor_response(object) {
            if let Some(response) = response.as_object() {
                let mut excluded = vec!["error", "errors"];
                if object
                    .get("resource_id")
                    .is_some_and(|id| response.get("id") == Some(id))
                {
                    excluded.push("id");
                }
                if object
                    .get("resource_id")
                    .is_some_and(|id| response.get("name") == Some(id))
                {
                    excluded.push("name");
                }
                if object
                    .get("provider_status")
                    .is_some_and(|status| response.get("status") == Some(status))
                {
                    excluded.push("status");
                }
                if response.get("truncated") == Some(&Value::Bool(true))
                    && response.contains_key("preview")
                {
                    excluded.extend(["preview", "truncated"]);
                }
                if response
                    .get("data")
                    .is_some_and(Self::stored_media_placeholders)
                {
                    excluded.push("data");
                }
                blocks.extend(Self::generic_object_view(
                    "provider-receipt",
                    "Vendor response",
                    response,
                    &excluded,
                ));
            } else {
                blocks.extend(Self::generic_value_blocks(
                    "provider-receipt",
                    "Vendor response",
                    response,
                ));
            }
        } else if cloud.is_some()
            && !plain_text.trim().is_empty()
            && blocks
                .iter()
                .all(|block| block.block_id() == Some("provider-meta"))
        {
            blocks.push(Self::markdown_block(
                "provider-response",
                Self::bounded_markdown(plain_text),
            ));
        }
        if blocks.len() == 1 && fields_are_absent(&blocks) && object.get("response").is_none() {
            blocks.push(Self::markdown_block(
                "provider-response",
                "No response details returned.",
            ));
        }
        blocks
    }

    fn stored_media_placeholders(value: &Value) -> bool {
        match value {
            Value::Array(items) => {
                !items.is_empty() && items.iter().all(Self::stored_media_placeholders)
            }
            Value::Object(fields) => {
                !fields.is_empty()
                    && fields.iter().all(|(key, value)| {
                        matches!(key.as_str(), "b64_json" | "base64" | "data")
                            && value
                                .as_str()
                                .is_some_and(|text| text.starts_with("[saved as attachment"))
                    })
            }
            _ => false,
        }
    }
}

fn fields_are_absent(blocks: &[ViewBlock]) -> bool {
    blocks[0].block_id() == Some("provider-meta")
        && blocks[0]
            .text_value()
            .is_some_and(|text| text.lines().count() == 1)
}
