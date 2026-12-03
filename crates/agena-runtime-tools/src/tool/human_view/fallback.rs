use std::borrow::Cow;

use agena_domain::text::{
    MarkerPlacement, truncate_head_tail_scalars, truncate_scalars_with_marker,
};
use agena_domain::{RawOutput, ViewBlock};
use agena_tool::{
    ToolResultData, embedded_result_json_offset, is_result_json_text, parse_result_json,
};
use serde_json::{Map, Value};

use super::{BuiltinHumanRenderer, builders::Projection};

impl BuiltinHumanRenderer {
    pub(super) fn fallback(raw: &RawOutput, data: &ToolResultData<'_>) -> Vec<ViewBlock> {
        let mut projection = Projection::default();
        let text = data.plain_text().trim();
        if let Some(value) = data.text_json() {
            Self::project_value(&mut projection, "text-data", "Details", value, 0);
        } else if !text.is_empty() {
            projection.push(Self::markdown_block(
                "text",
                Self::bounded_markdown(&Self::redacted_display_text(text)),
            ));
        }

        if let Some(payload) = raw.payload.as_ref().filter(|value| !value.is_null()) {
            match payload {
                Value::Object(object) => Self::project_object(
                    &mut projection,
                    "result",
                    "Details",
                    object,
                    0,
                    Some(raw.text_content()),
                    &[],
                ),
                Value::String(_) => {}
                value if Some(value) != data.text_json() => {
                    Self::project_value(&mut projection, "result", "Details", value, 0)
                }
                _ => {}
            }
        }
        projection.finish()
    }

    pub(super) fn humanize_key(key: &str) -> String {
        let mut label = String::with_capacity(key.len());
        let mut uppercase = true;
        for character in key.chars() {
            if matches!(character, '_' | '-' | '.') {
                label.push(' ');
                uppercase = true;
            } else if uppercase {
                label.extend(character.to_uppercase());
                uppercase = false;
            } else {
                label.push(character);
            }
        }
        label
    }

    pub(super) fn generic_field_value(value: &Value) -> String {
        match value {
            Value::Null => "—".to_owned(),
            Value::String(text) if text.trim().is_empty() => "—".to_owned(),
            _ => Self::bounded_generic_text(&Self::display_value(value)),
        }
    }

    pub(super) fn bounded_generic_text(value: &str) -> String {
        truncate_scalars_with_marker(
            value,
            Self::GENERIC_MAX_VALUE_CHARS,
            "… [truncated]",
            MarkerPlacement::AfterContent,
        )
        .text
    }

    pub(super) fn bounded_human_text(value: &str) -> String {
        truncate_head_tail_scalars(
            value,
            Self::HUMAN_TEXT_MAX_CHARS,
            1,
            2,
            "\n… [middle truncated in this view] …\n",
            MarkerPlacement::AfterContent,
        )
        .text
    }

    pub(super) fn bounded_generic_value(value: &Value) -> Value {
        match value {
            Value::String(text) => Value::String(Self::bounded_generic_text(
                &Self::redacted_display_text(text),
            )),
            Value::Object(_) | Value::Array(_) => Self::redacted_setting_value(value, None),
            _ => value.clone(),
        }
    }

    fn generic_skip_key(key: &str) -> bool {
        matches!(
            key,
            "input_schema"
                | "output_schema"
                | "schema"
                | "provider_raw"
                | "raw"
                | "trace"
                | "b64_json"
                | "base64"
                | "output_capture_error"
                | "post_edit_validation"
        )
    }

    fn sensitive_setting_key(key: &str) -> bool {
        let key = key.to_ascii_lowercase().replace(['-', ' '], "_");
        [
            "password",
            "passcode",
            "secret",
            "api_key",
            "apikey",
            "authorization",
            "access_token",
            "accesstoken",
            "refresh_token",
            "refreshtoken",
            "private_key",
            "privatekey",
            "credential",
            "cookie",
        ]
        .iter()
        .any(|marker| key.contains(marker))
            || key == "token"
            || key.ends_with("_token")
    }

    fn setting_path_is_sensitive(path: &str) -> bool {
        path.split(['.', '/', ':']).any(Self::sensitive_setting_key)
    }

    fn sensitive_record(object: &Map<String, Value>) -> bool {
        ["path", "key", "setting"].iter().any(|key| {
            object
                .get(*key)
                .and_then(Value::as_str)
                .is_some_and(Self::setting_path_is_sensitive)
        })
    }

    fn sensitive_field(key: &str, scoped: bool) -> bool {
        Self::sensitive_setting_key(key)
            || (scoped && matches!(key, "value" | "current" | "previous"))
    }

    fn redacted_value() -> Value {
        Value::String("[redacted]".to_owned())
    }

    pub(super) fn object_cell(object: &Map<String, Value>, key: &str) -> Value {
        let Some(value) = object.get(key) else {
            return Value::Null;
        };
        if Self::sensitive_field(key, Self::sensitive_record(object)) {
            return Self::redacted_value();
        }
        Self::bounded_generic_value(value)
    }

    pub(super) fn redacted_display_text(text: &str) -> Cow<'_, str> {
        if is_result_json_text(text) {
            return parse_result_json(text)
                .map_or(Cow::Borrowed("[structured preview unavailable]"), |value| {
                    Cow::Owned(Self::redacted_setting_value(&value, None).to_string())
                });
        }
        // Some opaque result strings have a prose prefix before a JSON object.
        if let Some(start) = embedded_result_json_offset(text) {
            return Cow::Owned(format!("{}[structured data omitted]", &text[..start]));
        }
        Cow::Borrowed(text)
    }

    pub(super) fn redacted_setting_value(value: &Value, path_hint: Option<&str>) -> Value {
        if path_hint.is_some_and(Self::setting_path_is_sensitive) {
            return Self::redacted_value();
        }
        Self::redact_bounded_value(value, 0, &mut 240)
    }

    fn redact_bounded_value(value: &Value, depth: usize, remaining: &mut usize) -> Value {
        if depth > 8 || *remaining == 0 {
            return Value::String("… [omitted]".to_owned());
        }
        *remaining -= 1;
        match value {
            Value::Object(object) => {
                let scoped = Self::sensitive_record(object);
                let mut result = Map::new();
                for (key, value) in object {
                    if *remaining == 0 {
                        result.insert("…".to_owned(), Value::String("fields omitted".into()));
                        break;
                    }
                    let value = if Self::sensitive_field(key, scoped) {
                        *remaining -= 1;
                        Self::redacted_value()
                    } else {
                        Self::redact_bounded_value(value, depth + 1, remaining)
                    };
                    result.insert(Self::bounded_generic_text(key), value);
                }
                Value::Object(result)
            }
            Value::Array(values) => {
                let mut result = Vec::new();
                for value in values {
                    if *remaining == 0 {
                        result.push(Value::String("… [items omitted]".into()));
                        break;
                    }
                    result.push(Self::redact_bounded_value(value, depth + 1, remaining));
                }
                Value::Array(result)
            }
            Value::String(text) if is_result_json_text(text) => parse_result_json(text)
                .map_or_else(
                    || Value::String("[structured preview unavailable]".into()),
                    |value| Self::redact_bounded_value(&value, depth + 1, remaining),
                ),
            Value::String(text) => Value::String(Self::bounded_generic_text(
                &Self::redacted_display_text(text),
            )),
            _ => value.clone(),
        }
    }

    pub(super) fn generic_value_blocks(id: &str, title: &str, value: &Value) -> Vec<ViewBlock> {
        let mut projection = Projection::default();
        Self::project_value(&mut projection, id, title, value, 0);
        projection.finish()
    }

    pub(super) fn generic_object_view(
        id: &str,
        title: &str,
        object: &Map<String, Value>,
        excluded: &[&str],
    ) -> Vec<ViewBlock> {
        let mut projection = Projection::default();
        Self::project_object(&mut projection, id, title, object, 0, None, excluded);
        projection.finish()
    }

    fn project_value(
        projection: &mut Projection,
        id: &str,
        title: &str,
        value: &Value,
        depth: usize,
    ) {
        if !projection.has_room() {
            return;
        }
        match value {
            Value::Object(object) if depth <= Self::GENERIC_MAX_DEPTH => {
                Self::project_object(projection, id, title, object, depth, None, &[])
            }
            Value::Array(values) if depth <= Self::GENERIC_MAX_DEPTH => {
                Self::project_array(projection, id, title, values, depth)
            }
            Value::Null => {}
            value => projection.push(Self::details_block(
                id,
                title,
                &[(title, Self::generic_field_value(value))],
            )),
        }
    }

    fn project_object(
        projection: &mut Projection,
        id: &str,
        title: &str,
        object: &Map<String, Value>,
        depth: usize,
        text_rendered: Option<&str>,
        excluded: &[&str],
    ) {
        let scoped = Self::sensitive_record(object);
        let scalars = object.iter().filter(|(key, value)| {
            !Self::generic_skip_key(key)
                && !excluded.contains(&key.as_str())
                && !value.is_null()
                && (Self::sensitive_field(key, scoped) || !(value.is_object() || value.is_array()))
                && !Self::technical_field(&Self::humanize_key(key))
                && !text_rendered.is_some_and(|text| {
                    key.as_str() == "text"
                        || (matches!(key.as_str(), "message" | "summary")
                            && value
                                .as_str()
                                .is_some_and(|value| value.trim() == text.trim()))
                })
        });
        let mut fields = scalars
            .take(25)
            .map(|(key, _)| {
                (
                    Self::humanize_key(key),
                    Self::generic_field_value(&Self::object_cell(object, key)),
                )
            })
            .collect::<Vec<_>>();
        if fields.len() == 25 {
            fields.truncate(24);
            fields.push(("More fields".into(), "omitted from this view".into()));
        }
        let labels = fields
            .iter()
            .map(|(label, _)| label.clone())
            .collect::<Vec<_>>();
        let fields = labels
            .iter()
            .zip(fields.into_iter().map(|(_, value)| value))
            .map(|(label, value)| (label.as_str(), value))
            .collect::<Vec<_>>();
        if !fields.is_empty() {
            projection.push(Self::details_block(id, title, &fields));
        }
        for (key, value) in object {
            if !projection.has_room() {
                break;
            }
            if Self::generic_skip_key(key)
                || excluded.contains(&key.as_str())
                || Self::sensitive_field(key, scoped)
                || !(value.is_array() || value.is_object())
            {
                continue;
            }
            Self::project_value(
                projection,
                &child_id(id, key),
                &Self::humanize_key(key),
                value,
                depth + 1,
            );
        }
    }

    fn project_array(
        projection: &mut Projection,
        id: &str,
        title: &str,
        values: &[Value],
        depth: usize,
    ) {
        if values.is_empty() {
            projection.push(Self::markdown_block(
                id,
                format!("### {}\nNo items.", Self::heading_text(title)),
            ));
            return;
        }
        let candidates = &values[..values.len().min(Self::GENERIC_MAX_ROWS)];
        if !candidates.iter().all(Value::is_object) {
            let mut body = format!("### {}", Self::heading_text(title));
            let mut shown = 0;
            for item in candidates {
                body.push_str(&format!(
                    "\n- {}",
                    Self::heading_text(&Self::generic_field_value(item))
                ));
                shown += 1;
                if body.len() >= Self::HUMAN_TEXT_MAX_CHARS {
                    break;
                }
            }
            projection.push(Self::markdown_block(id, Self::bounded_markdown(&body)));
            if let Some(status) = Self::omitted_rows(id, values.len(), shown) {
                projection.push(status);
            }
            return;
        }

        let mut columns = Vec::new();
        let mut omitted_columns = false;
        for object in candidates.iter().filter_map(Value::as_object) {
            let scoped = Self::sensitive_record(object);
            for (key, value) in object {
                if Self::generic_skip_key(key)
                    || Self::technical_field(&Self::humanize_key(key))
                    || ((value.is_array() || value.is_object())
                        && !Self::sensitive_field(key, scoped))
                    || columns.contains(&key.as_str())
                {
                    continue;
                }
                if columns.len() == Self::GENERIC_MAX_COLUMNS {
                    omitted_columns = true;
                    break;
                }
                columns.push(key.as_str());
            }
            if omitted_columns {
                break;
            }
        }

        let shown = if columns.is_empty() {
            candidates.len()
        } else {
            let rows = candidates
                .iter()
                .filter_map(Value::as_object)
                .map(|object| {
                    let scoped = Self::sensitive_record(object);
                    columns
                        .iter()
                        .map(|key| {
                            if object
                                .get(*key)
                                .is_some_and(|value| value.is_array() || value.is_object())
                                && !Self::sensitive_field(key, scoped)
                            {
                                Value::Null
                            } else {
                                Self::object_cell(object, key)
                            }
                        })
                        .collect()
                });
            projection.push_table_rows(
                id,
                columns.iter().map(|key| Self::humanize_key(key)).collect(),
                rows,
            )
        };
        if omitted_columns {
            projection.push(Self::markdown_block(
                format!("{id}-columns-omitted"),
                format!(
                    "_Additional columns omitted. Showing up to {} columns._",
                    Self::GENERIC_MAX_COLUMNS
                ),
            ));
        }
        if let Some(status) = Self::omitted_rows(id, values.len(), shown) {
            projection.push(status);
        }

        for (index, record) in candidates[..shown]
            .iter()
            .filter_map(Value::as_object)
            .enumerate()
        {
            let scoped = Self::sensitive_record(record);
            let label = ["title", "name", "id", "path", "file"]
                .iter()
                .find_map(|key| {
                    record
                        .get(*key)
                        .filter(|value| value.is_string() || value.is_number())
                })
                .map(Self::generic_field_value)
                .unwrap_or_else(|| format!("Row {}", index + 1));
            for (key, value) in record {
                if !projection.has_room() {
                    return;
                }
                if Self::generic_skip_key(key)
                    || Self::sensitive_field(key, scoped)
                    || !(value.is_array() || value.is_object())
                {
                    continue;
                }
                let child_id = child_id(&format!("{id}-row-{index}"), key);
                let child_title = format!("{label} · {}", Self::humanize_key(key));
                // Tables have no heading field. Keep their source record
                // visible when the nested value becomes its own table.
                if value.as_array().is_some_and(|items| {
                    !items.is_empty()
                        && items
                            .iter()
                            .take(Self::GENERIC_MAX_ROWS)
                            .all(Value::is_object)
                }) {
                    projection.push(Self::markdown_block(
                        format!("{child_id}-heading"),
                        format!("### {}", Self::heading_text(&child_title)),
                    ));
                }
                Self::project_value(projection, &child_id, &child_title, value, depth + 1);
            }
        }
    }

    pub(super) fn raw_flags(
        blocks: &mut Vec<ViewBlock>,
        raw: &RawOutput,
        data: &ToolResultData<'_>,
    ) {
        if let Some(error) = data
            .result_object()
            .and_then(|payload| payload.get("output_capture_error"))
            .and_then(Value::as_str)
        {
            blocks.push(Self::details_block(
                "capture-error",
                "Output capture interrupted",
                &[(
                    "Reason",
                    Self::bounded_generic_text(&Self::redacted_display_text(error)),
                )],
            ));
        }
        let mut fields = Vec::new();
        if raw.truncated {
            fields.push(("Output", "truncated".to_owned()));
        }
        if !raw.managed_outputs.is_empty() {
            fields.push((
                "Managed output",
                raw.managed_outputs
                    .iter()
                    .take(Self::GENERIC_MAX_ROWS)
                    .map(|item| Self::bounded_generic_text(&item.path))
                    .collect::<Vec<_>>()
                    .join(", "),
            ));
        }
        blocks.extend(Self::details_block_if_nonempty(
            "output-meta",
            "Output status",
            &fields,
        ));
    }

    pub(super) fn append_unrendered_payload_text(
        blocks: &mut Vec<ViewBlock>,
        key: &str,
        data: &ToolResultData<'_>,
    ) {
        let text = data.plain_text().trim();
        let object = data.result_object();
        if text.is_empty() {
            if key == "mcp.tools.call"
                && let Some(value) = data.text_json()
                && !object
                    .zip(value.as_object())
                    .is_some_and(|(payload, text)| std::ptr::eq(payload, text))
                && object.and_then(|object| object.get("structured_content")) != Some(value)
                && object.is_some_and(|object| {
                    object.contains_key("content") || object.contains_key("structured_content")
                })
            {
                blocks.extend(Self::generic_value_blocks(
                    "output-text",
                    "Additional output",
                    value,
                ));
            }
            return;
        }

        let shell_output_rendered = ["terminal-screen", "terminal-output", "output"]
            .iter()
            .any(|id| blocks.iter().any(|block| block.block_id() == Some(id)));
        if shell_output_rendered
            || (key == "fs.read_many" && text.starts_with("===== "))
            || (key == "session.rename" && text.starts_with("Renamed session #"))
            || (key == "report.findings"
                && object.is_some_and(|object| object.contains_key("findings")))
        {
            return;
        }

        let mut notes = None;
        if let Some(object) = object {
            let rendered_body = match key {
                "web.fetch" | "web.read" => object.get("markdown"),
                "browser.content" => object.get("content"),
                _ if blocks
                    .iter()
                    .any(|block| block.block_id() == Some("memory-body")) =>
                {
                    object.get("body")
                }
                _ if blocks.iter().any(|block| {
                    matches!(block.block_id(), Some("browser-tree" | "browser-text"))
                }) =>
                {
                    Self::browser_snapshot_object(object)
                        .and_then(|snapshot| snapshot.get("tree").or_else(|| snapshot.get("text")))
                }
                _ => None,
            };
            if let Some((before, after)) = rendered_body
                .and_then(Value::as_str)
                .filter(|body| !body.trim().is_empty())
                .and_then(|body| text.split_once(body.trim()))
            {
                let before = if matches!(key, "web.fetch" | "web.read") {
                    before
                        .lines()
                        .filter(|line| {
                            !["Page ID:", "Characters:", "Snapshot:"]
                                .iter()
                                .any(|prefix| line.starts_with(prefix))
                        })
                        .collect::<Vec<_>>()
                        .join("\n")
                } else {
                    before.trim().to_owned()
                };
                let after = if key == "browser.content"
                    && after.trim().starts_with("Continue with content_id ")
                {
                    ""
                } else {
                    after
                };
                notes = Some(
                    [before.trim(), after.trim()]
                        .into_iter()
                        .filter(|note| !note.is_empty())
                        .collect::<Vec<_>>()
                        .join("\n\n"),
                );
            }
            if key == "mcp.tools.call"
                && object
                    .get("content")
                    .and_then(Value::as_array)
                    .is_some_and(|items| {
                        items
                            .iter()
                            .take(Self::MAX_DOCUMENT_BLOCKS / 2)
                            .filter_map(|item| item.get("text").and_then(Value::as_str))
                            .collect::<Vec<_>>()
                            .join("\n")
                            .trim()
                            == text
                    })
            {
                return;
            }
            if key == "web.fetch_many"
                && object
                    .get("results")
                    .and_then(Value::as_array)
                    .is_some_and(|results| {
                        results.iter().take(Self::GENERIC_MAX_ROWS).any(|result| {
                            result["page"]["markdown"].as_str().is_some_and(|body| {
                                !body.trim().is_empty() && text.contains(body.trim())
                            })
                        })
                    })
            {
                return;
            }
        }
        let text = notes.as_deref().unwrap_or(text).trim();
        if text.is_empty() {
            return;
        }
        let preview = Self::bounded_markdown(&Self::redacted_display_text(text));
        let covered = |value: &str| value.contains(text) || value.contains(preview.as_str());
        if !blocks.iter().any(|block| match block {
            ViewBlock::Command { stdout, stderr, .. } => covered(stdout) || covered(stderr),
            _ => block.text_value().is_some_and(covered),
        }) {
            blocks.push(Self::markdown_block("output-text", preview));
        }
    }

    pub(super) fn empty_state_block(tool_name: &str) -> ViewBlock {
        let key = agena_tool::normalized_tool_identity(tool_name);
        if key.starts_with("chatgpt.") || key.starts_with("claude.") || key.starts_with("gemini.") {
            let operation = key
                .rsplit('.')
                .next()
                .map(Self::humanize_key)
                .unwrap_or_else(|| "Operation".to_owned());
            let operation_id = operation.to_ascii_lowercase().replace(' ', "-");
            return Self::markdown_block(
                format!("provider-{operation_id}-empty"),
                format!(
                    "### {}\nNo result returned.",
                    Self::provider_operation_label(key.as_str())
                ),
            );
        }
        if key.starts_with("tools.") || key.starts_with("plugins.") {
            let subject = if key.contains("plugins") {
                "plugins"
            } else if key.ends_with("tags") || key.ends_with("_tags") {
                "tool tags"
            } else {
                "tools"
            };
            return Self::markdown_block(
                "discovery-empty",
                format!(
                    "### {}\nNo matching {subject} found.",
                    Self::humanize_key(subject)
                ),
            );
        }

        let operation = key
            .rsplit('.')
            .next()
            .map(Self::humanize_key)
            .unwrap_or_else(|| "Tool result".to_owned());
        let id = if key.is_empty() {
            "tool-empty".to_owned()
        } else {
            format!("{}-empty", key.replace('.', "-"))
        };
        Self::markdown_block(id, format!("### {operation}\nNo result returned."))
    }
}

fn child_id(parent: &str, key: &str) -> String {
    // Escape the separator and every other non-alphanumeric byte so this
    // path is injective even for keys such as `a_b` and `a-b`.
    let mut id = format!("{parent}-");
    for byte in key.bytes() {
        if byte.is_ascii_alphanumeric() {
            id.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            let _ = write!(id, "%{byte:02x}");
        }
    }
    id
}
