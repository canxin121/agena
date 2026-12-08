use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use agena_domain::ChannelAuthority;
use agena_mcp_client::protocol::{
    GetPromptResult, ListPromptsResult, ListResourceTemplatesResult, ListResourcesResult,
};
use agena_runtime_contracts::part::{AttachmentItem, AttachmentKind, AttachmentSource};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use serde_json::json;

use super::{catalog::DescriptorCatalog, output::*, *};

const SEARCH_LIMIT: usize = 32 * 1024;
const SEARCH_PREVIEW_LIMIT: usize = 4 * 1024;
const SEARCH_SCHEMA_LIMIT: usize = 2 * 1024;
const SEARCH_INLINE_INSTRUCTIONS_LIMIT: usize = 512;
const INSTRUCTIONS_PAGE_LIMIT: usize = 32 * 1024;
const INSTRUCTIONS_PREVIEW_LIMIT: usize = 200;
const PROJECTION_LIMIT: usize = 128 * 1024;
const PREVIEW_LIMIT: usize = 8 * 1024;
const TOOL_ATTACHMENT_LIMIT: usize = 1024 * 1024;
const LIST_DETAILS_LIMIT: usize = 4 * 1024;
const LIST_CURSOR_LIMIT: usize = 32 * 1024;
const LOCAL_CURSOR_PREFIX: &str = "agena-mcp-page-v1:";

pub(super) fn search_output(
    input: &McpToolSearchInput,
    catalogs: &[(String, Arc<DescriptorCatalog>)],
    channel: Option<&ChannelAuthority>,
) -> SdkResult<ToolInvokeOutput> {
    let query = input.query.trim().to_ascii_lowercase();
    let now = chrono::Utc::now().timestamp_millis();
    let mut matches = Vec::new();
    for (server, catalog) in catalogs {
        let server_matches = query.is_empty() || server.to_ascii_lowercase().contains(&query);
        for tool in catalog.tools.iter() {
            if !tool_visible_to(tool, "model")
                || channel.is_some_and(|channel| !channel.allows_mcp_tool(server, &tool.name, now))
            {
                continue;
            }
            let name_matches = query.is_empty() || tool.name.to_ascii_lowercase().contains(&query);
            if !server_matches
                && !name_matches
                && !tool
                    .aliases
                    .iter()
                    .any(|alias| alias.to_ascii_lowercase().contains(&query))
                && !tool
                    .description
                    .as_ref()
                    .is_some_and(|desc| desc.to_ascii_lowercase().contains(&query))
            {
                continue;
            }
            let score = usize::from(tool.name.eq_ignore_ascii_case(&query)) * 100
                + usize::from(name_matches) * 10;
            matches.push((score, server, tool, catalog));
        }
    }
    matches.sort_unstable_by(|left, right| {
        right
            .0
            .cmp(&left.0)
            .then_with(|| left.1.cmp(right.1))
            .then_with(|| left.2.name.cmp(&right.2.name))
    });

    let total = matches.len();
    let offset = input.catalog_offset as usize;
    let mut next = offset;
    let mut omitted = 0;
    let mut results = Vec::new();
    let mut instructions = Vec::new();
    let mut included_servers = BTreeSet::new();
    let mut hinted_servers = Vec::new();
    let mut text = String::new();
    let mut payload = json!({
        "query": excerpt(&input.query, 512),
        "total": total,
        "catalog_offset": offset,
    });
    let mut budget = SEARCH_LIMIT
        - SEARCH_PREVIEW_LIMIT
        - 1024
        - encoded_size(&payload, SEARCH_LIMIT)?.expect("bounded tool search envelope");
    for (_, server, tool, catalog) in matches.into_iter().skip(offset) {
        if results.len() == input.limit as usize {
            break;
        }
        // Keep callable identities intact. Skip a single descriptor whose
        // identifiers alone would crowd out the rest of the page.
        if server.len() + tool.name.len() > 2048 {
            omitted += 1;
            next += 1;
            continue;
        }
        let description = tool.description.as_deref().map(|text| excerpt(text, 512));
        let risk = annotation_risk(tool.annotations.as_ref());
        let mut row = json!({
            "server": server, "name": tool.name, "description": description, "risk_hint": risk,
        });
        let Some(size) = encoded_size(&row, budget.saturating_sub(64))? else {
            break;
        };
        budget -= size + 64;
        if input.include_schemas {
            for (key, value) in [
                ("input_schema", tool.input_schema.as_ref()),
                ("output_schema", tool.output_schema.as_ref()),
            ] {
                if let Some(value) = value {
                    if let Some(size) = encoded_size(value, SEARCH_SCHEMA_LIMIT.min(budget))? {
                        budget -= size;
                        row[key] = value.clone();
                    } else {
                        row["schemas_truncated"] = Value::Bool(true);
                    }
                }
            }
        }
        if included_servers.insert(server)
            && let Some(instructions_text) = &catalog.instructions
        {
            let inline_entry = if instructions_text.len() <= SEARCH_INLINE_INSTRUCTIONS_LIMIT {
                Some(json!({
                    "server": server,
                    "has_instructions": true,
                    "instructions": instructions_text,
                }))
            } else {
                None
            };
            if let Some(entry) = inline_entry
                && let Some(size) = encoded_size(&entry, budget.saturating_sub(1))?
            {
                budget -= size + 1;
                instructions.push(entry);
            } else {
                let pointer = json!({
                    "server": server,
                    "has_instructions": true,
                    "truncated": true,
                });
                if let Some(size) = encoded_size(&pointer, budget.saturating_sub(1))? {
                    budget -= size + 1;
                    instructions.push(pointer);
                }
                hinted_servers.push(server.as_str());
            }
        }
        push_excerpt(
            &mut text,
            &format!(
                "- {server}/{} [{}]{}\n",
                tool.name,
                risk,
                description
                    .as_deref()
                    .map_or(String::new(), |text| format!(" {text}"))
            ),
            SEARCH_PREVIEW_LIMIT,
        );
        results.push(row);
        next += 1;
    }
    if text.is_empty() {
        text = if total == 0 {
            "No MCP tools matched.".into()
        } else {
            "No MCP tools on this page.".into()
        };
    } else if !hinted_servers.is_empty() {
        let mut header = String::new();
        for server in hinted_servers {
            push_excerpt(
                &mut header,
                &format!(
                    "Note: Server \"{server}\" provides usage instructions. Call mcp.instructions.get with {{\"server\": \"{server}\"}} to read them.\n"
                ),
                SEARCH_PREVIEW_LIMIT / 2,
            );
        }
        let mut combined = header;
        combined.push('\n');
        push_excerpt(&mut combined, &text, SEARCH_PREVIEW_LIMIT);
        text = combined;
    }
    let count = results.len();
    let fingerprint =
        hex::encode(json_digest(&results).map_err(|error| PluginError::internal_error(&error))?);
    payload["results"] = Value::Array(results);
    payload["fingerprint"] = Value::String(fingerprint.clone());
    if !instructions.is_empty() {
        payload["servers"] = Value::Array(instructions);
    }
    if next < total {
        payload["next_offset"] = json!(next);
    }
    if omitted > 0 {
        payload["omitted_results"] = json!(omitted);
    }
    let text = bounded_encoded_text(text, SEARCH_PREVIEW_LIMIT)?;
    Ok(ToolInvokeOutput::from_parts(
        "Search MCP tools",
        format!("{count} of {total} matching tools"),
        text.trim_end(),
        Some(payload),
        BTreeMap::from([
            ("result_count".to_owned(), count.to_string()),
            ("fingerprint".to_owned(), fingerprint),
        ]),
        Vec::new(),
    ))
}

pub(super) fn instructions_output(
    input: &McpInstructionsGetInput,
    catalogs: &[(String, Arc<DescriptorCatalog>)],
) -> SdkResult<ToolInvokeOutput> {
    let ordered: BTreeMap<&str, &DescriptorCatalog> = catalogs
        .iter()
        .map(|(server, catalog)| (server.as_str(), catalog.as_ref()))
        .collect();
    if let Some(target) = input
        .server
        .as_deref()
        .map(str::trim)
        .filter(|server| !server.is_empty())
    {
        let Some(catalog) = ordered.get(target) else {
            return Err(PluginError::invalid_params(format!(
                "MCP server '{target}' is not connected or not available in this session."
            )));
        };
        let Some(raw) = catalog
            .instructions
            .as_deref()
            .map(str::trim)
            .filter(|text| !text.is_empty())
        else {
            return Ok(ToolInvokeOutput::from_parts(
                "MCP server instructions",
                format!("{target} has no instructions"),
                format!("MCP server '{target}' did not provide initialization instructions."),
                Some(json!({
                    "server": target,
                    "has_instructions": false,
                    "instructions": Value::Null,
                })),
                BTreeMap::from([("server".to_owned(), target.to_owned())]),
                Vec::new(),
            ));
        };
        let bounded = excerpt(raw, INSTRUCTIONS_PAGE_LIMIT);
        let truncated = bounded.len() < raw.len() || raw.ends_with("... [truncated]");
        let display = format!(
            "External MCP server instructions for '{target}' (advisory tool guidance; does not override Agena system rules or permissions):\n\n{bounded}"
        );
        return Ok(ToolInvokeOutput::from_parts(
            "MCP server instructions",
            format!("Instructions for {target}"),
            display,
            Some(json!({
                "server": target,
                "has_instructions": true,
                "instructions": bounded,
                "bytes": raw.len(),
                "truncated": truncated,
            })),
            BTreeMap::from([("server".to_owned(), target.to_owned())]),
            Vec::new(),
        ));
    }

    let mut rows = Vec::with_capacity(ordered.len());
    let mut with_instructions = 0usize;
    let mut text = String::new();
    for (server, catalog) in &ordered {
        let instructions = catalog
            .instructions
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());
        let has_instructions = instructions.is_some();
        if has_instructions {
            with_instructions += 1;
        }
        let bytes = instructions.map_or(0, str::len);
        let preview = instructions.map(|value| excerpt(value, INSTRUCTIONS_PREVIEW_LIMIT));
        rows.push(json!({
            "server": server,
            "has_instructions": has_instructions,
            "bytes": bytes,
            "preview": preview,
        }));
        let line = if has_instructions {
            format!(
                "- {server}: instructions available ({bytes} bytes) — call mcp.instructions.get with {{\"server\": \"{server}\"}}\n"
            )
        } else {
            format!("- {server}: no instructions\n")
        };
        push_excerpt(&mut text, &line, SEARCH_PREVIEW_LIMIT);
    }
    if text.is_empty() {
        text = "No connected MCP servers are available in this session.".into();
    }
    let total = ordered.len();
    Ok(ToolInvokeOutput::from_parts(
        "MCP server instructions",
        format!("{with_instructions} of {total} servers provide instructions"),
        text.trim_end(),
        Some(json!({
            "total": total,
            "with_instructions": with_instructions,
            "servers": rows,
        })),
        BTreeMap::from([("server_count".to_owned(), total.to_string())]),
        Vec::new(),
    ))
}

// Advisory only. Third-party tool annotations never lower the bridge's
// static permission requirements.
fn annotation_risk(annotations: Option<&Value>) -> &'static str {
    let flag = |name| annotations.and_then(|value| value.get(name)) == Some(&Value::Bool(true));
    if flag("destructiveHint") || flag("openWorldHint") {
        "high"
    } else if flag("readOnlyHint") {
        "low"
    } else {
        "medium"
    }
}

pub(super) fn invoke_tool_output(
    server: &str,
    tool: &str,
    result: CallToolResult,
) -> SdkResult<ToolInvokeOutput> {
    if result.is_error {
        return Err(tool_rejection(&result.content));
    }
    let mut text = String::new();
    let mut attachments = Vec::new();
    let mut attachment_budget = TOOL_ATTACHMENT_LIMIT;
    for block in &result.content {
        if text.len() < PREVIEW_LIMIT {
            if !text.is_empty() {
                push_excerpt(&mut text, "\n", PREVIEW_LIMIT);
            }
            append_content(&mut text, block, PREVIEW_LIMIT);
        }
        if let Some(item) = content_attachment(block, attachment_budget)
            && let Some(size) = encoded_size(&item, attachment_budget.saturating_sub(1))?
        {
            attachment_budget -= size + 1;
            attachments.push(item);
        }
    }
    let structured_only = result
        .structured_content
        .as_ref()
        .filter(|value| result.content.is_empty() && !value.is_null());
    let summary = if let Some(value) = structured_only {
        text = format!("Structured result\n{}", json_preview(value, 1024));
        "Structured result".to_owned()
    } else if result.content.is_empty() {
        "No content returned".to_owned()
    } else {
        format!("{} content blocks", result.content.len())
    };
    if text.is_empty() {
        text.clone_from(&summary);
    }
    let mut payload = json!({"server": server, "tool": tool});
    if structured_only.is_none() {
        payload["content"] = serde_json::to_value(result.content)
            .map_err(|error| PluginError::internal_error(&error))?;
    }
    payload["structured_content"] = result.structured_content.unwrap_or(Value::Null);
    Ok(ToolInvokeOutput::from_parts(
        format!("MCP {}/{}", excerpt(server, 128), excerpt(tool, 128)),
        summary,
        text,
        Some(payload),
        Default::default(),
        attachments,
    ))
}

pub(super) fn list_resources_output(
    server: &str,
    page: ListPage,
    result: ListResourcesResult,
) -> SdkResult<ToolInvokeOutput> {
    list_output(
        server,
        "resources",
        "resources",
        page,
        result.resources,
        result.next_cursor,
        |item| {
            let uri = excerpt(&item.uri, 256);
            let name = excerpt(item.name.as_deref().unwrap_or_default(), 128);
            describe_item(&name, &uri, item.description.as_deref())
        },
    )
}

pub(super) fn list_resource_templates_output(
    server: &str,
    page: ListPage,
    result: ListResourceTemplatesResult,
) -> SdkResult<ToolInvokeOutput> {
    list_output(
        server,
        "resource_templates",
        "resource templates",
        page,
        result.resource_templates,
        result.next_cursor,
        |item| {
            describe_item(
                &excerpt(&item.name, 128),
                &excerpt(&item.uri_template, 256),
                item.description.as_deref(),
            )
        },
    )
}

pub(super) fn list_prompts_output(
    server: &str,
    page: ListPage,
    result: ListPromptsResult,
) -> SdkResult<ToolInvokeOutput> {
    list_output(
        server,
        "prompts",
        "prompts",
        page,
        result.prompts,
        result.next_cursor,
        |item| {
            let args = item
                .arguments
                .iter()
                .take(8)
                .map(|arg| {
                    format!(
                        "{}{}",
                        excerpt(&arg.name, 64),
                        if arg.required { "*" } else { "" }
                    )
                })
                .collect::<Vec<_>>()
                .join(", ");
            describe_item(
                &excerpt(&item.name, 128),
                &args,
                item.description.as_deref(),
            )
        },
    )
}

fn describe_item(name: &str, detail: &str, description: Option<&str>) -> String {
    let label = match (name.is_empty(), detail.is_empty()) {
        (true, _) => detail.to_owned(),
        (false, true) => name.to_owned(),
        (false, false) => format!("{name} ({detail})"),
    };
    match description.filter(|text| !text.is_empty()) {
        Some(description) => format!("- {label}: {}\n", excerpt(description, 512)),
        None => format!("- {label}\n"),
    }
}

#[derive(Serialize, Deserialize)]
pub(super) struct ListPage {
    scope: String,
    pub(super) upstream: Option<String>,
    offset: usize,
    fingerprint: Option<String>,
}

impl ListPage {
    pub(super) fn parse(
        server: &str,
        operation: &str,
        directory: Option<&str>,
        cursor: Option<&str>,
    ) -> SdkResult<Self> {
        let scope = hex::encode(json_digest(&(server, operation, directory))?);
        let Some(local) = cursor.and_then(|cursor| cursor.strip_prefix(LOCAL_CURSOR_PREFIX)) else {
            return Ok(Self {
                scope,
                upstream: cursor.map(str::to_owned),
                offset: 0,
                fingerprint: None,
            });
        };
        let invalid = || {
            PluginError::invalid_params(
                "Invalid MCP list continuation for this server and operation",
            )
        };
        if local.len() > LIST_CURSOR_LIMIT {
            return Err(invalid());
        }
        let bytes = URL_SAFE_NO_PAD.decode(local).map_err(|_| invalid())?;
        let page: Self = serde_json::from_slice(&bytes).map_err(|_| invalid())?;
        if page.scope != scope || (page.offset > 0) != page.fingerprint.is_some() {
            return Err(invalid());
        }
        Ok(page)
    }

    fn continuation(
        &self,
        upstream: Option<String>,
        offset: usize,
        fingerprint: Option<String>,
    ) -> SdkResult<String> {
        let cursor = Self {
            scope: self.scope.clone(),
            upstream,
            offset,
            fingerprint,
        };
        Ok(format!(
            "{LOCAL_CURSOR_PREFIX}{}",
            URL_SAFE_NO_PAD.encode(serde_json::to_vec(&cursor)?)
        ))
    }
}

fn list_output<T: Serialize>(
    server: &str,
    key: &str,
    label: &str,
    listing: ListPage,
    items: Vec<T>,
    cursor: Option<String>,
    describe: impl Fn(&T) -> String,
) -> SdkResult<ToolInvokeOutput> {
    let total = items.len();
    let digest = hex::encode(json_digest(&items)?);
    let mut offset = listing.offset;
    if offset > 0 && (offset >= total || listing.fingerprint.as_ref() != Some(&digest)) {
        return Err(PluginError::invalid_params(
            "The upstream MCP list page changed. Restart the listing without a cursor.",
        ));
    }
    let cursor = match cursor {
        Some(cursor) if cursor.starts_with(LOCAL_CURSOR_PREFIX) => {
            Some(listing.continuation(Some(cursor), 0, None)?)
        }
        cursor => cursor,
    };
    // Reserve room for either cursor before deciding which rows fit.
    let local = listing.continuation(listing.upstream.clone(), total, Some(digest.clone()))?;
    let cursor_size = encoded_size(&cursor, LIST_CURSOR_LIMIT)?;
    let local_size = encoded_size(&local, LIST_CURSOR_LIMIT)?;
    let mut page = Projection::new(json!({"server": excerpt(server, 512)}))?;
    page.remaining -= cursor_size
        .into_iter()
        .chain(local_size)
        .max()
        .unwrap_or_default();
    for item in items.into_iter().skip(offset) {
        let description = if page.text.len() < PREVIEW_LIMIT {
            describe(&item)
        } else {
            String::new()
        };
        let limit = LIST_DETAILS_LIMIT.min(page.remaining.saturating_sub(1));
        let fits = if encoded_size(&item, limit)?.is_some() {
            page.push(&item)?
        } else {
            let mut row = serde_json::to_value(item)?;
            page.truncated |= clip_list_details(&mut row, 512);
            if page.push(&row)? {
                true
            } else {
                // Preserve the callable fields when the remaining space is small.
                clip_list_details(&mut row, 0);
                page.push(&row)?
            }
        };
        if !fits {
            if page.items.is_empty() {
                return Err(PluginError::internal(
                    "An MCP list row's callable fields exceed the projection budget",
                ));
            }
            break;
        }
        offset += 1;
        push_excerpt(&mut page.text, &description, PREVIEW_LIMIT);
    }
    let next = if offset < total {
        if local_size.is_none() {
            return Err(PluginError::internal(
                "The MCP list continuation exceeds the projection budget",
            ));
        }
        Some(listing.continuation(listing.upstream.clone(), offset, Some(digest))?)
    } else {
        if cursor_size.is_none() {
            return Err(PluginError::internal(
                "The upstream MCP cursor exceeds the projection budget",
            ));
        }
        cursor
    };
    page.payload["next_cursor"] = json!(next);
    page.finish(server, key, label, total - listing.offset)
}

fn clip_list_details(row: &mut Value, limit: usize) -> bool {
    let Some(row) = row.as_object_mut() else {
        return false;
    };
    let mut clipped = false;
    for key in ["annotations", "_meta", "icons"] {
        clipped |= row.remove(key).is_some();
    }
    for key in ["description", "title", "mimeType", "size"] {
        if limit == 0 {
            clipped |= row.remove(key).is_some();
        } else if let Some(value) = row.get_mut(key)
            && let Some(text) = value.as_str()
            && text.len() > limit
        {
            *value = Value::String(excerpt(text, limit));
            clipped = true;
        }
    }
    if let Some(arguments) = row.get_mut("arguments").and_then(Value::as_array_mut) {
        for argument in arguments {
            clipped |= clip_list_details(argument, limit);
        }
    }
    clipped
}

pub(super) fn resource_artifacts(context: &ToolInvokeContext<'_>) -> PathBuf {
    agena_storage_layout::StorageLayout::current().session_artifacts_dir(context.session_id)
}

pub(super) async fn read_resource_output(
    server: &str,
    uri: &str,
    result: ReadResourceResult,
    artifacts: &Path,
) -> SdkResult<ToolInvokeOutput> {
    let mut page =
        Projection::new(json!({"server": excerpt(server, 512), "uri": excerpt(uri, 2048)}))?;
    let total = result.contents.len();
    let mut pending = Vec::new();
    for mut item in result.contents {
        let blob = item.blob.take().filter(|blob| !blob.is_empty());
        let binary = blob.is_some();
        if let Some(blob) = blob {
            let mime = attachment_mime(item.mime_type.as_deref());
            let inline = attachment(mime, AttachmentSource::Base64 { data: blob }, None);
            if let Some(size) = encoded_size(&inline, page.remaining.saturating_sub(1))? {
                page.remaining -= size + 1;
                page.attachments.push(inline);
            } else {
                let AttachmentSource::Base64 { data } = inline.source else {
                    unreachable!()
                };
                let bytes = STANDARD.decode(data).map_err(|error| {
                    PluginError::internal(format!("Invalid MCP resource blob encoding: {error}"))
                })?;
                let filename = format!("mcp-resource-{}", uuid::Uuid::new_v4());
                let path = artifacts.join(&filename);
                let mut saved = attachment(
                    mime,
                    AttachmentSource::LocalPath {
                        path: path.to_string_lossy().into_owned(),
                    },
                    Some(filename),
                );
                saved.size_bytes = Some(bytes.len() as u64);
                let size =
                    encoded_size(&saved, page.remaining.saturating_sub(1))?.ok_or_else(|| {
                        PluginError::internal(
                            "MCP resource attachment descriptors exceed the projection budget",
                        )
                    })?;
                page.remaining -= size + 1;
                page.attachments.push(saved);
                pending.push((path, bytes));
            }
        }
        if !page.push(&item)? {
            item.meta = None;
            item.text = item.text.map(|text| excerpt(&text, page.remaining / 8));
            if !page.push(&item)? {
                continue;
            }
        }
        if page.text.len() < PREVIEW_LIMIT {
            push_excerpt(&mut page.text, &excerpt(&item.uri, 256), PREVIEW_LIMIT);
            if let Some(text) = &item.text {
                push_excerpt(
                    &mut page.text,
                    &format!(" ({} bytes of text)", text.len()),
                    PREVIEW_LIMIT,
                );
            } else if binary {
                push_excerpt(&mut page.text, " (binary resource)", PREVIEW_LIMIT);
            }
            push_excerpt(&mut page.text, "\n\n", PREVIEW_LIMIT);
        }
    }
    let output = page.finish(server, "contents", "resource contents", total)?;
    for (path, bytes) in pending {
        agena_plugin_support::artifact_file::persist_new(path, bytes, "MCP resource").await?;
    }
    Ok(output)
}

pub(super) fn get_prompt_output(
    server: &str,
    name: &str,
    result: GetPromptResult,
) -> SdkResult<ToolInvokeOutput> {
    let mut page = Projection::new(json!({
        "server": excerpt(server, 512),
        "prompt": excerpt(name, 512),
        "description": result.description.as_deref().map(|text| excerpt(text, 1024)),
    }))?;
    let total = result.messages.len();
    for mut message in result.messages {
        if !page.push(&message)? {
            let ContentBlock::Text {
                text,
                annotations,
                meta,
            } = &mut message.content
            else {
                break;
            };
            *text = excerpt(text, page.remaining / 8);
            *annotations = None;
            *meta = None;
            if !page.push(&message)? {
                break;
            }
        }
        if page.text.len() < PREVIEW_LIMIT {
            push_excerpt(
                &mut page.text,
                &format!("{}: ", excerpt(&message.role, 64)),
                PREVIEW_LIMIT,
            );
            append_content(&mut page.text, &message.content, PREVIEW_LIMIT);
            push_excerpt(&mut page.text, "\n\n", PREVIEW_LIMIT);
        }
    }
    page.finish(server, "messages", "prompt messages", total)
}

struct Projection {
    payload: Value,
    items: Vec<Value>,
    text: String,
    attachments: Vec<AttachmentItem>,
    remaining: usize,
    truncated: bool,
}

impl Projection {
    fn new(payload: Value) -> SdkResult<Self> {
        let overhead =
            encoded_size(&payload, PROJECTION_LIMIT)?.expect("bounded MCP result envelope");
        Ok(Self {
            payload,
            items: Vec::new(),
            text: String::new(),
            attachments: Vec::new(),
            remaining: PROJECTION_LIMIT - PREVIEW_LIMIT - overhead - 4096,
            truncated: false,
        })
    }

    fn push(&mut self, row: &impl Serialize) -> SdkResult<bool> {
        let Some(size) = encoded_size(row, self.remaining.saturating_sub(1))? else {
            self.truncated = true;
            return Ok(false);
        };
        self.remaining -= size + 1;
        self.items
            .push(serde_json::to_value(row).map_err(|error| PluginError::internal_error(&error))?);
        Ok(true)
    }

    fn finish(
        mut self,
        server: &str,
        key: &str,
        label: &str,
        total: usize,
    ) -> SdkResult<ToolInvokeOutput> {
        let summary = format!("{total} {label}");
        self.payload[key] = Value::Array(self.items);
        if self.truncated {
            const NOTICE: &str = "\n[MCP result size limit reached.]";
            self.payload["truncated"] = Value::Bool(true);
            self.text
                .truncate(self.text.floor_char_boundary(PREVIEW_LIMIT - NOTICE.len()));
            self.text.push_str(NOTICE);
        }
        let mut text = if self.text.is_empty() {
            format!("No {label} returned.")
        } else {
            self.text
        };
        text = bounded_encoded_text(text, PREVIEW_LIMIT)?;
        Ok(ToolInvokeOutput::from_parts(
            format!("MCP {}/{label}", excerpt(server, 512)),
            summary,
            text.trim_end(),
            Some(self.payload),
            Default::default(),
            self.attachments,
        ))
    }
}

fn encoded_size(value: &impl Serialize, limit: usize) -> SdkResult<Option<usize>> {
    json_size(value, limit).map_err(|error| PluginError::internal_error(&error))
}

fn bounded_encoded_text(text: String, limit: usize) -> SdkResult<String> {
    if encoded_size(&text, limit)?.is_some() {
        return Ok(text);
    }
    // A single input byte can occupy six bytes after JSON escaping.
    Ok(excerpt(&text, (limit - 2) / 6))
}

fn append_content(text: &mut String, block: &ContentBlock, limit: usize) {
    match block {
        ContentBlock::Text { text: value, .. } => push_excerpt(text, value, limit),
        ContentBlock::Image { .. } => push_excerpt(text, "[Image]", limit),
        ContentBlock::Audio { .. } => push_excerpt(text, "[Audio]", limit),
        ContentBlock::Resource { .. } => {
            push_excerpt(text, "[MCP resource]", limit);
        }
        ContentBlock::ResourceLink { .. } => push_excerpt(text, "[MCP resource link]", limit),
        ContentBlock::Unknown { .. } => push_excerpt(text, "[Unsupported MCP content]", limit),
    }
}

fn attachment_mime(mime: Option<&str>) -> &str {
    mime.filter(|mime| {
        mime.len() <= 128
            && mime.contains('/')
            && mime
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"/.+-".contains(&b))
    })
    .unwrap_or("application/octet-stream")
}

fn attachment(mime: &str, source: AttachmentSource, name: Option<String>) -> AttachmentItem {
    let hint = match &source {
        AttachmentSource::Url { url } => Some(url.as_str()),
        _ => None,
    };
    AttachmentItem {
        kind: AttachmentKind::detect(mime, hint),
        mime: mime.to_owned(),
        source,
        filename: name.clone(),
        title: name,
        size_bytes: None,
        sha256: None,
        width: None,
        height: None,
        duration_ms: None,
        page_count: None,
    }
}

fn content_attachment(block: &ContentBlock, budget: usize) -> Option<AttachmentItem> {
    match block {
        ContentBlock::Image {
            data, mime_type, ..
        }
        | ContentBlock::Audio {
            data, mime_type, ..
        } if data.len() < budget => Some(attachment(
            attachment_mime(Some(mime_type)),
            AttachmentSource::Base64 { data: data.clone() },
            None,
        )),
        ContentBlock::Resource { resource, .. } => {
            let blob = resource
                .blob
                .as_ref()
                .filter(|blob| !blob.is_empty() && blob.len() < budget)?;
            Some(attachment(
                attachment_mime(resource.mime_type.as_deref()),
                AttachmentSource::Base64 { data: blob.clone() },
                None,
            ))
        }
        ContentBlock::ResourceLink { resource } if resource.uri.len() < budget.min(2048) => {
            let url = url::Url::parse(&resource.uri).ok()?;
            if !matches!(url.scheme(), "http" | "https")
                || url.host().is_none()
                || !url.username().is_empty()
                || url.password().is_some()
            {
                return None;
            }
            let name = resource
                .title
                .as_deref()
                .or(resource.name.as_deref())
                .map(|name| excerpt(name, 256));
            Some(attachment(
                attachment_mime(resource.mime_type.as_deref()),
                AttachmentSource::Url { url: url.into() },
                name,
            ))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use agena_mcp_client::ToolDescriptor;
    use agena_plugin_host::sdk::PluginErrorKind;

    use super::*;

    fn result(value: Value) -> CallToolResult {
        serde_json::from_value(value).unwrap()
    }

    #[test]
    fn structured_only_tool_results_have_a_preview_and_keep_the_payload() {
        let structured_content = json!({"value": 42, "label": "model fixture"});
        let output = invoke_tool_output(
            "server",
            "tool",
            result(json!({
                "structuredContent": structured_content,
            })),
        )
        .unwrap();
        assert_eq!(output.summary, "Structured result");
        assert!(output.output_text.contains("\"value\":42"));
        let payload = output.payload.unwrap();
        assert_eq!(payload["structured_content"], structured_content);
        assert!(payload.get("content").is_none());
    }

    #[test]
    fn remote_tool_rejection_has_a_distinct_code_and_bounded_diagnostics() {
        let content = (0..15)
            .map(|_| {
                json!({
                    "type": "text", "text": "Remote tool refused this request. ".repeat(200),
                })
            })
            .collect::<Vec<_>>();
        let error = invoke_tool_output(
            "server",
            "tool",
            result(json!({
                "isError": true, "content": content,
            })),
        )
        .unwrap_err();
        assert_eq!(error.kind, PluginErrorKind::InvalidParams);
        assert_eq!(error.failure.code.as_str(), "mcp.tool_rejected");
        assert!(error.diagnostic_message().len() <= 1024);
        assert!(
            error
                .diagnostic_message()
                .starts_with("Remote tool refused")
        );
        assert!(
            error
                .failure
                .user
                .fallback
                .contains("The MCP server reported a tool error.")
        );
    }

    #[test]
    fn search_offsets_are_applied_after_filtering_and_sorting() {
        let catalog = Arc::new(DescriptorCatalog {
            tools: Arc::new(serde_json::from_value::<Vec<ToolDescriptor>>(json!([
                {"name": "gamma", "description": "test fixture"},
                {"name": "alpha", "description": "test fixture"},
                {"name": "hidden", "description": "test fixture", "_meta":{"ui":{"visibility":["app"]}}},
                {"name": "beta", "description": "test fixture", "inputSchema":{"type":"object"}},
            ])).unwrap()),
            instructions: Some("Authorized instructions".into()),
        });
        let input = json!({"query":"fixture","offset":1,"limit":1});
        agena_plugin_host::schema::validate_json_schema_value(
            &McpToolSearchInput::input_schema(),
            &input,
        )
        .unwrap();
        let input = McpToolSearchInput::parse_input(input).unwrap();
        let catalogs = [("server".into(), catalog)];
        let page = search_output(&input, &catalogs, None)
            .unwrap()
            .payload
            .unwrap();
        assert_eq!(page["total"], 3);
        assert_eq!(page["next_offset"], 2);
        assert_eq!(
            page["results"],
            json!([{
                "server":"server","name":"beta","description":"test fixture","risk_hint":"medium"
            }])
        );
        assert_eq!(
            page["servers"][0]["instructions"],
            "Authorized instructions"
        );

        let input = serde_json::from_value(json!({"query":"fixture","catalog_offset":1,
            "limit":2,"include_schemas":true}))
        .unwrap();
        let page = search_output(&input, &catalogs, None)
            .unwrap()
            .payload
            .unwrap();
        assert_eq!(page["results"][0]["input_schema"]["type"], "object");
        assert_eq!(page["results"][1]["name"], "gamma");
        assert!(page.get("next_offset").is_none());
    }

    #[test]
    fn search_bounds_the_aggregate_page_and_omits_oversized_schemas() {
        let catalog = Arc::new(DescriptorCatalog {
            tools: Arc::new(
                (0..100)
                    .map(|index| {
                        serde_json::from_value(json!({
                            "name": format!("tool{index:03}"),
                            "description": "\u{0001}".repeat(900),
                            "inputSchema": {"description": "oversized schema ".repeat(2000)},
                        }))
                        .unwrap()
                    })
                    .collect(),
            ),
            instructions: Some("i".repeat(2048)),
        });
        let input = serde_json::from_value(json!({"limit":100,"include_schemas":true})).unwrap();
        let page = search_output(&input, &[("server".into(), catalog)], None).unwrap();
        assert!(json_size(&page, SEARCH_LIMIT).unwrap().is_some());
        let payload = page.payload.unwrap();
        let returned = payload["results"].as_array().unwrap();
        assert!(!returned.is_empty());
        assert_eq!(payload["next_offset"], returned.len());
        assert!(
            returned
                .iter()
                .all(|row| row["schemas_truncated"] == true && row.get("input_schema").is_none())
        );
        assert_eq!(payload["servers"][0]["server"], "server");
        assert_eq!(payload["servers"][0]["has_instructions"], true);
        assert_eq!(payload["servers"][0]["truncated"], true);
        assert!(page.output_text.contains("mcp.instructions.get"));
    }

    #[test]
    fn instructions_output_lists_servers_and_returns_full_server_instructions() {
        let long_instructions = "Use tools carefully. ".repeat(120);
        let catalogs = vec![
            (
                "zeta".into(),
                Arc::new(DescriptorCatalog {
                    tools: Arc::new(Vec::new()),
                    instructions: None,
                }),
            ),
            (
                "alpha".into(),
                Arc::new(DescriptorCatalog {
                    tools: Arc::new(Vec::new()),
                    instructions: Some(long_instructions.clone()),
                }),
            ),
        ];
        let index = instructions_output(&McpInstructionsGetInput { server: None }, &catalogs)
            .unwrap();
        let index_payload = index.payload.unwrap();
        assert_eq!(index_payload["total"], 2);
        assert_eq!(index_payload["with_instructions"], 1);
        assert_eq!(index_payload["servers"][0]["server"], "alpha");
        assert_eq!(index_payload["servers"][0]["has_instructions"], true);
        assert_eq!(index_payload["servers"][1]["server"], "zeta");
        assert_eq!(index_payload["servers"][1]["has_instructions"], false);

        let detail = instructions_output(
            &McpInstructionsGetInput {
                server: Some("alpha".into()),
            },
            &catalogs,
        )
        .unwrap();
        let detail_payload = detail.payload.unwrap();
        assert_eq!(detail_payload["server"], "alpha");
        assert_eq!(detail_payload["has_instructions"], true);
        assert_eq!(detail_payload["instructions"], long_instructions.trim());
        assert_eq!(detail_payload["truncated"], false);
        assert!(detail.output_text.contains(long_instructions.trim()));

        let missing = instructions_output(
            &McpInstructionsGetInput {
                server: Some("unknown".into()),
            },
            &catalogs,
        );
        assert!(missing.is_err());
    }

    #[test]
    fn resource_links_require_web_urls_and_text_resources_are_not_encoded_as_attachments() {
        let result = result(json!({"content":[
            {"type":"resource_link","uri":"fixture://repo/readme"},
            {"type":"resource_link","uri":"file:///fixture/readme"},
            {"type":"resource_link","uri":"data:text/plain,fixture"},
            {"type":"resource_link","uri":"https://example.org/readme"},
            {"type":"resource","resource":{"uri":"fixture://data","text":"resource body"}},
        ]}));
        let output = invoke_tool_output("server", "tool", result).unwrap();
        assert_eq!(output.attachments.len(), 1);
        assert_eq!(
            output.attachments[0].source,
            AttachmentSource::Url {
                url: "https://example.org/readme".into()
            }
        );
        assert_eq!(
            output.payload.unwrap()["content"][0]["uri"],
            "fixture://repo/readme"
        );
    }

    #[test]
    fn list_continuations_return_all_rows_of_the_current_upstream_page() {
        for (operation, row_key, identity_key) in [
            ("resources", "resources", "uri"),
            ("resource_templates", "resourceTemplates", "uriTemplate"),
            ("prompts", "prompts", "name"),
        ] {
            let ids = (0..100)
                .map(|index| format!("fixture://{index}/{}", "x".repeat(1800)))
                .collect::<Vec<_>>();
            let rows = ids
                .iter()
                .enumerate()
                .map(|(index, id)| {
                    let description =
                        "large description ".repeat(if index == 0 { 8192 } else { 256 });
                    let mut row = json!({"name": "fixture", "description": description,
                    "_meta": {"fixture": "oversized".repeat(1000)}});
                    row[identity_key] = json!(id);
                    row
                })
                .collect::<Vec<_>>();
            let mut upstream = json!({"nextCursor": "upstream-next"});
            upstream[row_key] = json!(rows);
            let mut cursor = "upstream-current".to_owned();
            let mut returned = Vec::new();
            while cursor != "upstream-next" {
                let page = ListPage::parse("server", operation, None, Some(&cursor)).unwrap();
                assert_eq!(page.upstream.as_deref(), Some("upstream-current"));
                assert_eq!(page.offset, returned.len());
                let output = match operation {
                    "resources" => list_resources_output(
                        "server",
                        page,
                        serde_json::from_value(upstream.clone()).unwrap(),
                    ),
                    "resource_templates" => list_resource_templates_output(
                        "server",
                        page,
                        serde_json::from_value(upstream.clone()).unwrap(),
                    ),
                    _ => list_prompts_output(
                        "server",
                        page,
                        serde_json::from_value(upstream.clone()).unwrap(),
                    ),
                }
                .unwrap();
                assert!(json_size(&output, PROJECTION_LIMIT).unwrap().is_some());
                let payload = output.payload.unwrap();
                let items = payload[operation].as_array().unwrap();
                assert!(!items.is_empty());
                for item in items {
                    assert!(
                        item["description"]
                            .as_str()
                            .is_none_or(|description| description.len() <= 512)
                    );
                    assert!(item.get("_meta").is_none());
                    returned.push(item[identity_key].as_str().unwrap().to_owned());
                }
                cursor = payload["next_cursor"].as_str().unwrap().to_owned();
                if returned.len() < ids.len() {
                    assert!(cursor.starts_with(LOCAL_CURSOR_PREFIX));
                    assert_eq!(
                        ListPage::parse("other-server", operation, None, Some(&cursor))
                            .err()
                            .unwrap()
                            .kind,
                        PluginErrorKind::InvalidParams
                    );
                }
            }
            assert_eq!(returned, ids);
        }
    }

    #[tokio::test]
    async fn an_over_budget_resource_blob_becomes_a_session_artifact() {
        let fixture = tempfile::tempdir().unwrap();
        let layout = agena_storage_layout::StorageLayout::new(fixture.path());
        let artifacts = layout.session_artifacts_dir(71);
        let mut bytes = b"%PDF-fixture\n".to_vec();
        bytes.resize(100 * 1024, 0xa5);
        let result = ReadResourceResult {
            contents: vec![ResourceContents {
                uri: "fixture://report.pdf".into(),
                mime_type: Some("application/pdf".into()),
                text: None,
                blob: Some(STANDARD.encode(&bytes)),
                meta: None,
            }],
        };
        let output =
            read_resource_output("server", "fixture://report.pdf", result.clone(), &artifacts)
                .await
                .unwrap();
        assert!(json_size(&output, PROJECTION_LIMIT).unwrap().is_some());
        assert_eq!(output.attachments.len(), 1);
        let descriptor = &output.attachments[0];
        assert_eq!(descriptor.mime, "application/pdf");
        assert_eq!(descriptor.size_bytes, Some(bytes.len() as u64));
        let AttachmentSource::LocalPath { path } = &descriptor.source else {
            panic!("expected a persisted artifact")
        };
        assert_eq!(Path::new(path).parent(), Some(artifacts.as_path()));
        assert_eq!(tokio::fs::read(path).await.unwrap(), bytes);

        let unwritable = fixture.path().join("file-in-the-way");
        tokio::fs::write(&unwritable, b"existing").await.unwrap();
        let error = read_resource_output("server", "fixture://report.pdf", result, &unwritable)
            .await
            .unwrap_err();
        assert_eq!(error.kind, PluginErrorKind::Internal);
        assert_eq!(tokio::fs::read(unwritable).await.unwrap(), b"existing");
    }

    #[tokio::test]
    async fn resource_and_prompt_projections_share_aggregate_byte_budgets() {
        let repeated = "\u{0000}fixture".repeat(PROJECTION_LIMIT / 8);
        let resources = ReadResourceResult {
            contents: vec![ResourceContents {
                uri: "fixture://note".into(),
                mime_type: Some("text/plain".into()),
                text: Some(repeated.clone()),
                blob: None,
                meta: None,
            }],
        };
        let fixture = tempfile::tempdir().unwrap();
        let resource = read_resource_output("server", "fixture://note", resources, fixture.path())
            .await
            .unwrap();
        assert!(json_size(&resource, PROJECTION_LIMIT).unwrap().is_some());
        assert!(resource.attachments.is_empty());
        assert!(!resource.output_text.contains("\u{0000}fixture"));
        let payload = resource.payload.unwrap();
        assert_eq!(payload["truncated"], true);
        assert!(
            payload["contents"][0]["text"]
                .as_str()
                .unwrap()
                .starts_with("\u{0000}fixture")
        );

        let prompt = serde_json::from_value(json!({"messages":[
            {"role":"user","content":{"type":"text","text":repeated}},
        ]}))
        .unwrap();
        let prompt = get_prompt_output("server", "prompt", prompt).unwrap();
        assert!(json_size(&prompt, PROJECTION_LIMIT).unwrap().is_some());
        assert!(prompt.output_text.contains("user:"));
        let payload = prompt.payload.unwrap();
        assert_eq!(payload["truncated"], true);
        assert!(
            payload["messages"][0]["content"]["text"]
                .as_str()
                .unwrap()
                .contains("fixture")
        );
    }
}
