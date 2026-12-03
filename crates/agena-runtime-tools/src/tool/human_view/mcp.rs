use agena_domain::{ArtifactRef, ViewBlock};
use agena_tool::{ToolResultData, is_result_json_text, parse_result_json};
use serde_json::{Map, Value};

use super::BuiltinHumanRenderer;

impl BuiltinHumanRenderer {
    fn mcp_readable_content(
        id: &str,
        values: &[Value],
        structured: Option<&Value>,
        data: &ToolResultData<'_>,
    ) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        for (index, item) in values
            .iter()
            .take(Self::MAX_DOCUMENT_BLOCKS / 2)
            .enumerate()
        {
            let id = format!("{id}-{index}");
            let kind = item
                .get("type")
                .and_then(Value::as_str)
                .unwrap_or("resource");
            let value = item.get("resource").unwrap_or(item);
            if let Some(text) = value
                .as_str()
                .or_else(|| value.get("text").and_then(Value::as_str))
                .filter(|text| !text.trim().is_empty())
            {
                if is_result_json_text(text) {
                    let legacy_value;
                    let parsed = if text.trim() == data.source_text().trim() {
                        data.text_json()
                    } else {
                        legacy_value = parse_result_json(text);
                        legacy_value.as_ref()
                    };
                    if let Some(parsed) = parsed {
                        if Some(parsed) != structured {
                            blocks.extend(Self::generic_value_blocks(&id, "Content", parsed));
                        }
                    } else {
                        blocks.push(Self::markdown_block(
                            id,
                            "Structured content preview unavailable.",
                        ));
                    }
                    continue;
                }
                let uri = value.get("uri").and_then(Value::as_str).unwrap_or_default();
                let mime = value
                    .get("mimeType")
                    .or_else(|| value.get("mime_type"))
                    .and_then(Value::as_str)
                    .unwrap_or_default();
                let language = match mime {
                    "application/json" => Some("json"),
                    "text/javascript" | "application/javascript" => Some("javascript"),
                    "text/x-python" => Some("python"),
                    "text/plain" => Some("text"),
                    _ => None,
                };
                let text = Self::redacted_display_text(text);
                if let Some(language) = language {
                    blocks.push(Self::markdown_code_block(
                        id,
                        if uri.is_empty() { "Content" } else { uri },
                        &text,
                        Some(language),
                    ));
                } else {
                    if !uri.is_empty() {
                        blocks.push(Self::markdown_block(
                            format!("{id}-uri"),
                            Self::inline_code(uri),
                        ));
                    }
                    blocks.push(Self::markdown_block(id, Self::bounded_markdown(&text)));
                }
                continue;
            }
            if let Some(resource) = value.as_object() {
                let media = Self::mcp_media_block(&id, kind, resource);
                if let Some(media) = media {
                    blocks.push(media);
                } else {
                    blocks.extend(Self::generic_object_view(
                        &id,
                        if kind == "resource_link" {
                            "Resource link"
                        } else {
                            "Resource"
                        },
                        resource,
                        &["blob", "data", "type", "_meta", "annotations"],
                    ));
                }
            }
        }
        if values.is_empty() {
            blocks.push(Self::markdown_block(id, "No content returned."));
        }
        blocks.extend(Self::omitted_rows(
            id,
            values.len(),
            Self::MAX_DOCUMENT_BLOCKS / 2,
        ));
        blocks
    }

    fn mcp_media_block(id: &str, kind: &str, resource: &Map<String, Value>) -> Option<ViewBlock> {
        let mime = resource
            .get("mimeType")
            .or_else(|| resource.get("mime_type"))
            .and_then(Value::as_str)
            .unwrap_or("application/octet-stream");
        let name = Self::object_string(resource, "title")
            .or_else(|| Self::object_string(resource, "name"));
        if let Some(data) = resource
            .get("data")
            .or_else(|| resource.get("blob"))
            .and_then(Value::as_str)
        {
            if data.len() > Self::MAX_DOCUMENT_BYTES - 512 {
                return Some(Self::details_block(
                    id,
                    "MCP attachment",
                    &[
                        ("Kind", Self::humanize_key(kind)),
                        ("Media type", mime.to_owned()),
                        (
                            "Availability",
                            "Attachment exceeds the inline preview limit".to_owned(),
                        ),
                    ],
                ));
            }
            if !mime.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'/' | b'+' | b'.' | b'-')
            }) {
                return None;
            }
            return Some(ViewBlock::Media {
                id: Some(id.to_owned()),
                artifact: ArtifactRef {
                    uri: format!("data:{mime};base64,{data}"),
                    mime: mime.to_owned(),
                    name,
                    size_bytes: None,
                    sha256: None,
                },
            });
        }
        if matches!(kind, "resource_link" | "resourceLink") {
            return Self::details_block_if_nonempty(
                id,
                "Resource link",
                &[
                    ("Name", name.unwrap_or_default()),
                    ("URI", Self::object_text(resource, "uri")),
                    ("Media type", mime.to_owned()),
                    ("Description", Self::object_text(resource, "description")),
                ],
            );
        }
        None
    }

    fn prompt_arguments(value: &Value) -> String {
        if let Some(arguments) = value.as_array() {
            let mut labels = arguments
                .iter()
                .take(12)
                .filter_map(|argument| {
                    let name = argument
                        .get("name")
                        .and_then(Value::as_str)
                        .or_else(|| argument.as_str())?;
                    let required = if argument["required"] == true {
                        " (required)"
                    } else {
                        ""
                    };
                    let description = argument
                        .get("description")
                        .and_then(Value::as_str)
                        .filter(|text| !text.is_empty())
                        .map(|text| format!(" – {}", Self::bounded_generic_text(text)))
                        .unwrap_or_default();
                    Some(format!("{name}{required}{description}"))
                })
                .collect::<Vec<_>>();
            if arguments.len() > 12 {
                labels.push(format!("{} more arguments", arguments.len() - 12));
            }
            return Self::bounded_generic_text(&labels.join("; "));
        }
        Self::generic_field_value(value)
    }

    pub(super) fn specific_mcp_blocks(
        key: &str,
        object: &Map<String, Value>,
        data: &ToolResultData<'_>,
    ) -> Vec<ViewBlock> {
        let mut blocks = Vec::new();
        let uri = Self::object_text(object, "uri");
        let uri_in_content = key == "mcp.resources.read"
            && Self::object_array(object, "contents").is_some_and(|contents| {
                contents
                    .iter()
                    .any(|content| content.get("uri").and_then(Value::as_str) == Some(uri.as_str()))
            });
        let identity = [
            ("Server", Self::object_text(object, "server")),
            ("Tool", Self::object_text(object, "tool")),
            ("URI", if uri_in_content { String::new() } else { uri }),
            ("Prompt", Self::object_text(object, "prompt")),
            ("Next cursor", Self::object_text(object, "next_cursor")),
        ];
        if let Some(block) = Self::details_block_if_nonempty("mcp-meta", "MCP result", &identity) {
            blocks.push(block);
        }

        match key {
            "mcp.resources.list" => {
                if let Some(resources) = Self::object_array(object, "resources")
                    && let Some(table) = Self::scalar_table(
                        "mcp-resources",
                        "Resources",
                        resources,
                        &[
                            ("name", "Name"),
                            ("uri", "URI"),
                            ("mime_type", "MIME"),
                            ("description", "Description"),
                        ],
                    )
                {
                    blocks.push(table);
                } else if object
                    .get("resources")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty)
                {
                    blocks.push(Self::markdown_block(
                        "mcp-resources",
                        "### Resources\nNo MCP resources found.",
                    ));
                }
            }
            "mcp.resources.templates.list" => {
                if let Some(templates) = Self::object_array(object, "resource_templates")
                    && let Some(table) = Self::scalar_table(
                        "mcp-resource-templates",
                        "Resource templates",
                        templates,
                        &[
                            ("name", "Name"),
                            ("uri_template", "URI template"),
                            ("mime_type", "MIME"),
                            ("description", "Description"),
                        ],
                    )
                {
                    blocks.push(table);
                } else if object
                    .get("resource_templates")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty)
                {
                    blocks.push(Self::markdown_block(
                        "mcp-resource-templates",
                        "### Resource templates\nNo MCP resource templates found.",
                    ));
                }
            }
            "mcp.resources.read" => {
                blocks.extend(Self::mcp_readable_content(
                    "mcp-resource-contents",
                    Self::object_array(object, "contents")
                        .map(Vec::as_slice)
                        .unwrap_or_default(),
                    None,
                    data,
                ));
            }
            "mcp.prompts.list" => {
                if let Some(prompts) = Self::object_array(object, "prompts") {
                    let rows = Self::limited_rows(prompts, |prompt| {
                        let prompt = prompt.as_object()?;
                        Some(vec![
                            Self::object_cell(prompt, "name"),
                            Self::object_cell(prompt, "description"),
                            prompt
                                .get("arguments")
                                .filter(|value| !value.is_null())
                                .map(|value| Value::String(Self::prompt_arguments(value)))
                                .unwrap_or(Value::Null),
                        ])
                    });
                    blocks.push(
                        Self::table_block(
                            "mcp-prompts",
                            vec!["Name", "Description", "Arguments"],
                            rows,
                        )
                        .unwrap_or_else(|| {
                            Self::markdown_block("mcp-prompts", "No MCP prompts found.")
                        }),
                    );
                }
            }
            "mcp.prompts.get" => {
                if let Some(messages) = Self::object_array(object, "messages") {
                    for (index, message) in messages
                        .iter()
                        .take(Self::MAX_DOCUMENT_BLOCKS / 2)
                        .enumerate()
                    {
                        let role = message
                            .get("role")
                            .and_then(Value::as_str)
                            .unwrap_or("Message");
                        blocks.push(Self::markdown_block(
                            format!("mcp-prompt-role-{index}"),
                            format!("### {}", Self::heading_text(role)),
                        ));
                        let content = message.get("content").unwrap_or(message);
                        blocks.extend(Self::mcp_readable_content(
                            &format!("mcp-prompt-messages-{index}"),
                            content
                                .as_array()
                                .map_or_else(|| std::slice::from_ref(content), Vec::as_slice),
                            None,
                            data,
                        ));
                    }
                    blocks.extend(Self::omitted_rows(
                        "mcp-prompt-messages",
                        messages.len(),
                        Self::MAX_DOCUMENT_BLOCKS / 2,
                    ));
                    if messages.is_empty() {
                        blocks.push(Self::markdown_block(
                            "mcp-prompt-messages",
                            "No prompt messages returned.",
                        ));
                    }
                }
            }
            "mcp.tools.call" => {
                if object.get("is_error").and_then(Value::as_bool) == Some(true) {
                    blocks.push(Self::markdown_block(
                        "mcp-error",
                        "**Tool reported an error.**",
                    ));
                }
                let structured = object
                    .get("structured_content")
                    .filter(|value| !value.is_null());
                if let Some(content) = Self::object_array(object, "content")
                    && (!content.is_empty()
                        || object.get("structured_content").is_none_or(Value::is_null))
                {
                    blocks.extend(Self::mcp_readable_content(
                        "mcp-content",
                        content,
                        structured,
                        data,
                    ));
                }
                if let Some(structured) = structured {
                    blocks.extend(Self::generic_value_blocks(
                        "mcp-structured-content",
                        "Result details",
                        structured,
                    ));
                }
            }
            "mcp.tools.search" => {
                if let Some(block) = Self::details_block_if_nonempty(
                    "mcp-search-meta",
                    "MCP tool search",
                    &[
                        ("Query", Self::object_text(object, "query")),
                        ("Total", Self::object_text(object, "total")),
                        (
                            "Index fingerprint",
                            Self::object_text(object, "index_fingerprint"),
                        ),
                    ],
                ) {
                    blocks.push(block);
                }
                if let Some(results) = Self::object_array(object, "results")
                    && let Some(table) = Self::scalar_table(
                        "mcp-tools",
                        "Matching MCP tools",
                        results,
                        &[
                            ("server", "Server"),
                            ("name", "Name"),
                            ("title", "Title"),
                            ("description", "Description"),
                            ("risk_hint", "Risk"),
                        ],
                    )
                {
                    blocks.push(table);
                } else if let Some(results) = object.get("results").and_then(Value::as_array)
                    && !results.is_empty()
                {
                    blocks.extend(Self::generic_value_blocks(
                        "mcp-tools",
                        "Matching MCP tools",
                        &Value::Array(results.clone()),
                    ));
                } else if object
                    .get("results")
                    .and_then(Value::as_array)
                    .is_some_and(Vec::is_empty)
                {
                    blocks.push(Self::markdown_block(
                        "mcp-tools",
                        "### Matching MCP tools\nNo matching MCP tools found.",
                    ));
                }
            }
            "mcp.connections.list" => {
                if let Some(connections) = Self::object_array(object, "connections") {
                    if let Some(table) = Self::scalar_table(
                        "mcp-connections",
                        "MCP connections",
                        connections,
                        &[
                            ("id", "ID"),
                            ("name", "Name"),
                            ("scope", "Scope"),
                            ("state", "Status"),
                            ("tool_count", "Tools"),
                            ("error", "Error"),
                        ],
                    ) {
                        blocks.push(table);
                    } else if connections.is_empty() {
                        blocks.push(Self::markdown_block(
                            "mcp-connections",
                            "### MCP connections\nNo MCP connections configured.",
                        ));
                    }
                }
            }
            "mcp.connections.get" | "mcp.connections.reconnect" => {
                let fields = [
                    ("Connection", Self::object_text(object, "id")),
                    ("Status", Self::object_text(object, "state")),
                    ("Tools", Self::object_text(object, "tool_count")),
                    ("Protocol", Self::object_text(object, "protocol_version")),
                    ("Error", Self::object_text(object, "error")),
                ];
                if let Some(block) =
                    Self::details_block_if_nonempty("mcp-connection", "MCP connection", &fields)
                {
                    blocks.push(block);
                }
                for (key, title) in [
                    ("oauth_health", "OAuth health"),
                    ("server_info", "Server"),
                    ("capabilities", "Capabilities"),
                ] {
                    if let Some(value) = object.get(key).filter(|value| !value.is_null()) {
                        blocks.extend(Self::generic_value_blocks(key, title, value));
                    }
                }
            }
            _ => {}
        }
        blocks
    }
}
